//! The relay's SQLite registry: devices, retired names, certificates and quota events.

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use caudra_connect::{
    PublicKey,
    api::{CertificateState, CertificateStatus, RenewalWindow},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use thiserror::Error;
use tokio::task::{JoinError, spawn_blocking};

use crate::{certificates::Issued, names::random_name};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const DAY_SECS: u64 = 24 * 60 * 60;
const WEEK_SECS: u64 = 7 * DAY_SECS;
const NAME_ATTEMPTS: usize = 16;
const SCOPE_REGISTRATION: &str = "registration";
const SCOPE_ORDER: &str = "order";
const STATE_PENDING: &str = "pending";
const STATE_ISSUED: &str = "issued";
const STATE_FAILED: &str = "failed";
/// Each entry upgrades the schema by one version, in order.
const MIGRATIONS: &[&str] = &["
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
"];

#[derive(Debug, Error)]
pub enum RegistryError {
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
    #[error("too many devices registered from this address today")]
    RegistrationQuota,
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
}

type Result<T, E = RegistryError> = std::result::Result<T, E>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub public_key: PublicKey,
    pub revoked: bool,
}

/// What a device's new certificate order asks for.
pub struct OrderRequest {
    pub device: String,
    pub key_hash: String,
    pub replaces: Option<String>,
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

    async fn call<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let connection = Arc::clone(&self.connection);
        spawn_blocking(move || work(&mut connection.lock().unwrap_or_else(PoisonError::into_inner)))
            .await?
    }

    /// Registers `public_key` under a fresh name, or returns its existing device. Only new
    /// devices count against `client`'s daily quota.
    pub async fn register(
        &self,
        public_key: PublicKey,
        client: String,
        limit: u32,
        now: u64,
    ) -> Result<DeviceRecord> {
        let since = sql_time(now.saturating_sub(DAY_SECS));
        let now = sql_time(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let id = public_key.device_id();
            if let Some(device) = device(&transaction, &id)? {
                if device.revoked {
                    return Err(RegistryError::Revoked);
                }
                transaction.execute(
                    "UPDATE devices SET last_seen = ?2 WHERE id = ?1",
                    params![id, now],
                )?;
                transaction.commit()?;
                return Ok(device);
            }
            if quota_used(&transaction, SCOPE_REGISTRATION, &client, since)? >= limit {
                return Err(RegistryError::RegistrationQuota);
            }
            let name = fresh_name(&transaction)?;
            transaction.execute(
                "INSERT INTO devices (id, name, public_key, created, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![id, name, public_key.to_string(), now],
            )?;
            record_quota(&transaction, SCOPE_REGISTRATION, &client, now)?;
            transaction.commit()?;
            Ok(DeviceRecord {
                id,
                name,
                public_key,
                revoked: false,
            })
        })
        .await
    }

    pub async fn device(&self, id: String) -> Result<Option<DeviceRecord>> {
        self.call(move |connection| device(connection, &id)).await
    }

    pub async fn touch(&self, ids: Vec<String>, now: u64) -> Result<()> {
        let now = sql_time(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            for id in ids {
                transaction.execute(
                    "UPDATE devices SET last_seen = ?2 WHERE id = ?1",
                    params![id, now],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    /// Revokes the device and retires its name. Returns the chain of its unexpired certificate,
    /// which the caller revokes with the CA.
    pub async fn revoke(&self, id: String, now: u64) -> Result<Option<String>> {
        let now = sql_time(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            transaction.execute("UPDATE devices SET revoked = 1 WHERE id = ?1", [&id])?;
            retire_name(&transaction, &id, now)?;
            let chain = transaction
                .query_row(
                    "SELECT chain FROM certificates
                     WHERE device = ?1 AND state = ?2 AND not_after > ?3
                     ORDER BY id DESC LIMIT 1",
                    params![id, STATE_ISSUED, now],
                    |row| row.get(0),
                )
                .optional()?;
            transaction.commit()?;
            Ok(chain)
        })
        .await
    }

    /// Removes devices unseen since `cutoff`, retiring their names for good, and forgets quota
    /// events no window looks at any more. Returns the retired names.
    pub async fn expire(&self, cutoff: u64, now: u64) -> Result<Vec<String>> {
        let quota_cutoff = sql_time(now.saturating_sub(WEEK_SECS));
        let (cutoff, now) = (sql_time(cutoff), sql_time(now));
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let expired: Vec<(String, String)> = transaction
                .prepare("SELECT id, name FROM devices WHERE last_seen < ?1")?
                .query_map([cutoff], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, _) in &expired {
                retire_name(&transaction, id, now)?;
                transaction.execute(
                    "UPDATE certificates SET chain = NULL WHERE device = ?1",
                    [id],
                )?;
                transaction.execute("DELETE FROM devices WHERE id = ?1", [id])?;
            }
            transaction.execute("DELETE FROM quota_events WHERE at < ?1", [quota_cutoff])?;
            transaction.commit()?;
            Ok(expired.into_iter().map(|(_, name)| name).collect())
        })
        .await
    }

    /// Records a pending order after checking that the key is new, that `replaces` names the
    /// current certificate, and that an order without `replaces` fits the weekly quota.
    pub async fn begin_order(&self, order: OrderRequest, limit: u32, now: u64) -> Result<i64> {
        let since = sql_time(now.saturating_sub(WEEK_SECS));
        let now = sql_time(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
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
                    if current_cert_id(&transaction, &order.device)?.as_ref() != Some(replaces) {
                        return Err(RegistryError::NotCurrent);
                    }
                }
                None => {
                    if quota_used(&transaction, SCOPE_ORDER, &order.device, since)? >= limit {
                        return Err(RegistryError::OrderQuota);
                    }
                    record_quota(&transaction, SCOPE_ORDER, &order.device, now)?;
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

    pub async fn finish_order(&self, row: i64, outcome: Result<Issued, String>) -> Result<()> {
        self.call(move |connection| {
            match outcome {
                Ok(issued) => connection.execute(
                    "UPDATE certificates SET state = ?2, cert_id = ?3, chain = ?4, not_after = ?5,
                     renewal_start = ?6, renewal_end = ?7 WHERE id = ?1",
                    params![
                        row,
                        STATE_ISSUED,
                        issued.cert_id,
                        issued.chain_pem,
                        sql_time(issued.not_after),
                        sql_time(issued.renewal.start),
                        sql_time(issued.renewal.end)
                    ],
                )?,
                Err(error) => connection.execute(
                    "UPDATE certificates SET state = ?2, error = ?3 WHERE id = ?1",
                    params![row, STATE_FAILED, error],
                )?,
            };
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
                                start: unix_time(start),
                                end: unix_time(end),
                            }),
                            _ => None,
                        };
                        Ok(CertificateStatus {
                            state: match state.as_str() {
                                STATE_ISSUED => CertificateState::Issued,
                                STATE_PENDING => CertificateState::Pending,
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
                                not_after: unix_time(row.get(3)?),
                                renewal: RenewalWindow {
                                    start: unix_time(row.get(4)?),
                                    end: unix_time(row.get(5)?),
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
                    sql_time(issued.not_after),
                    sql_time(issued.renewal.start),
                    sql_time(issued.renewal.end)
                ],
            )?;
            Ok(())
        })
        .await
    }
}

/// SQLite stores signed integers; unix seconds fit until long after anyone reads this.
fn sql_time(unix: u64) -> i64 {
    i64::try_from(unix).unwrap_or(i64::MAX)
}

fn unix_time(sql: i64) -> u64 {
    u64::try_from(sql).unwrap_or_default()
}

fn migrate(connection: &mut Connection) -> Result<()> {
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
    for (version, migration) in (1_i64..).zip(MIGRATIONS).skip(applied) {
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
            "SELECT name, public_key, revoked FROM devices WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get(2)?,
                ))
            },
        )
        .optional()?;
    row.map(|(name, public_key, revoked)| {
        Ok(DeviceRecord {
            id: id.to_owned(),
            name,
            public_key: PublicKey::parse(&public_key)
                .map_err(|_| RegistryError::Key(id.to_owned()))?,
            revoked,
        })
    })
    .transpose()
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

fn current_cert_id(transaction: &Transaction<'_>, device: &str) -> Result<Option<String>> {
    Ok(transaction
        .query_row(
            "SELECT cert_id FROM certificates WHERE device = ?1 AND state = ?2
             ORDER BY id DESC LIMIT 1",
            params![device, STATE_ISSUED],
            |row| row.get(0),
        )
        .optional()?)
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
    use caudra_connect::DeviceKey;
    use tempfile::TempDir;

    use super::*;

    const CLIENT: &str = "203.0.113.7";
    const NOW: u64 = 1_700_000_000;
    const LIMIT: u32 = 2;
    const KEY_HASH: &str = "key-hash";

    fn registry() -> (TempDir, Registry) {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join("relay.db")).unwrap();
        (directory, registry)
    }

    async fn register(registry: &Registry, now: u64) -> Result<DeviceRecord> {
        let key = DeviceKey::generate().unwrap().public_key();
        registry.register(key, CLIENT.into(), LIMIT, now).await
    }

    #[tokio::test]
    async fn reopening_keeps_devices_and_schema() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("relay.db");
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

    #[tokio::test]
    async fn expired_names_are_never_reused() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        let retired = registry.expire(NOW + 1, NOW + 1).await.unwrap();
        assert_eq!(retired, vec![device.name.clone()]);
        assert_eq!(registry.device(device.id.clone()).await.unwrap(), None);
        let again = registry
            .register(device.public_key, CLIENT.into(), LIMIT, NOW + 2)
            .await
            .unwrap();
        assert_ne!(again.name, device.name);
    }

    #[tokio::test]
    async fn revoked_device_cannot_register_again() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        registry.revoke(device.id.clone(), NOW).await.unwrap();
        assert!(matches!(
            registry
                .register(device.public_key, CLIENT.into(), LIMIT, NOW)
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
            let row = registry.begin_order(order, LIMIT, NOW).await.unwrap();
            registry
                .finish_order(row, Err("failed".into()))
                .await
                .unwrap();
        }
        let order = OrderRequest {
            device: device.id,
            key_hash: KEY_HASH.into(),
            replaces: None,
        };
        assert!(matches!(
            registry.begin_order(order, LIMIT, NOW).await,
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
        registry.begin_order(order, LIMIT, NOW).await.unwrap();
        registry.fail_pending_orders("restarted").await.unwrap();
        let status = registry.certificate(device.id).await.unwrap().unwrap();
        assert_eq!(status.state, CertificateState::Failed);
        assert_eq!(status.error.as_deref(), Some("restarted"));
    }
}
