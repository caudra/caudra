//! The client networks a relay admitted to each device and when each was last active, each kept
//! only as a keyed hash of the network, so the relay's database holds no client address. Beside
//! them, the devices that reached the review threshold, until the authority acknowledges each.

use rusqlite::{Connection, OptionalExtension, params};

use super::{DAY_SECS, FlaggedDevice, HOUR_SECS, Registry, Result, WEEK_SECS, sql_int, unix_int};

/// How stale a network's last activity may get before an admission writes it again.
pub const CLIENT_NETWORK_REFRESH_SECS: u64 = HOUR_SECS;
/// How long a flag stays pending before the relay gives up reporting it, as for a device zone
/// the relay no longer serves.
pub(crate) const PENDING_FLAG_LIFETIME_SECS: u64 = WEEK_SECS;
const REFRESH: &str =
    "UPDATE client_networks SET last_seen = ?3 WHERE device_id = ?1 AND network_mac = ?2";

/// Whether a device takes a client network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkAdmission {
    /// The network counts for the device, last active at `last_seen` as stored.
    Admitted { last_seen: u64 },
    /// The network is new to the device. `flagged` when it brought the device to the review
    /// threshold and no flag of the device's was raised in the last day.
    Added { flagged: bool },
    /// The device counts as many networks as it may, `counted` with when each was last active,
    /// until `until`, when the least recently active of them falls out of the window unless it
    /// is active again before then.
    Capped {
        until: u64,
        counted: Vec<(String, u64)>,
    },
}

/// The networks active for `device` since `since`, each with when it was last active.
fn active_networks(
    connection: &Connection,
    device: &str,
    since: i64,
) -> rusqlite::Result<Vec<(String, u64)>> {
    connection
        .prepare(
            "SELECT network_mac, last_seen FROM client_networks
             WHERE device_id = ?1 AND last_seen > ?2",
        )?
        .query_map(params![device, since], |row| {
            Ok((row.get(0)?, unix_int(row.get(1)?)))
        })?
        .collect()
}

impl Registry {
    /// Admits the network `mac` names to `device` when it was active for the device in the
    /// last day, writing its activity again once that is [`CLIENT_NETWORK_REFRESH_SECS`] old,
    /// or records it when the device counts fewer than `cap` networks active in that day. The
    /// network that brings the count to `review_at` also raises a flag for the authority of
    /// `device_zone` in the same transaction, once per device in any day.
    pub async fn admit_client_network(
        &self,
        device_zone: String,
        device: String,
        mac: String,
        review_at: u32,
        cap: u32,
        now: u64,
    ) -> Result<NetworkAdmission> {
        let since = sql_int(now.saturating_sub(DAY_SECS));
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let seen: Option<i64> = transaction
                .query_row(
                    "SELECT last_seen FROM client_networks
                     WHERE device_id = ?1 AND network_mac = ?2 AND last_seen > ?3",
                    params![device, mac, since],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(last_seen) = seen.map(unix_int) {
                if now.saturating_sub(last_seen) < CLIENT_NETWORK_REFRESH_SECS {
                    return Ok(NetworkAdmission::Admitted { last_seen });
                }
                transaction.execute(REFRESH, params![device, mac, sql_int(now)])?;
                transaction.commit()?;
                return Ok(NetworkAdmission::Admitted { last_seen: now });
            }
            let counted = active_networks(&transaction, &device, since)?;
            let networks = u32::try_from(counted.len()).unwrap_or(u32::MAX);
            if networks >= cap {
                let oldest = counted.iter().map(|(_, last_seen)| *last_seen).min();
                return Ok(NetworkAdmission::Capped {
                    until: oldest.unwrap_or(now).saturating_add(DAY_SECS),
                    counted,
                });
            }
            transaction.execute(
                "INSERT OR REPLACE INTO client_networks (device_id, network_mac, last_seen)
                 VALUES (?1, ?2, ?3)",
                params![device, mac, sql_int(now)],
            )?;
            let networks = networks.saturating_add(1);
            let flagged = networks == review_at
                && transaction.execute(
                    "INSERT INTO client_network_flags (device_zone, device_id, networks, flagged_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (device_zone, device_id) DO UPDATE SET
                         networks = excluded.networks, flagged_at = excluded.flagged_at,
                         reported = 0
                     WHERE client_network_flags.flagged_at <= ?5",
                    params![device_zone, device, networks, sql_int(now), since],
                )? > 0;
            transaction.commit()?;
            Ok(NetworkAdmission::Added { flagged })
        })
        .await
    }

    /// Records that a network the device admitted was active at `now`.
    pub async fn refresh_client_network(
        &self,
        device: String,
        mac: String,
        now: u64,
    ) -> Result<()> {
        self.call(move |connection| {
            connection.execute(REFRESH, params![device, mac, sql_int(now)])?;
            Ok(())
        })
        .await
    }

    /// The networks active for `device` in the day before `now`, each with when it was last
    /// active, changing nothing.
    pub async fn active_client_networks(
        &self,
        device: String,
        now: u64,
    ) -> Result<Vec<(String, u64)>> {
        let since = sql_int(now.saturating_sub(DAY_SECS));
        self.call(move |connection| Ok(active_networks(connection, &device, since)?))
            .await
    }

    /// The flags for the authority of `device_zone` it has not acknowledged, oldest first.
    pub async fn pending_client_network_flags(
        &self,
        device_zone: String,
    ) -> Result<Vec<FlaggedDevice>> {
        self.call(move |connection| {
            Ok(connection
                .prepare(
                    "SELECT device_id, networks, flagged_at FROM client_network_flags
                     WHERE device_zone = ?1 AND reported = 0 ORDER BY flagged_at, device_id",
                )?
                .query_map([device_zone], |row| {
                    Ok(FlaggedDevice {
                        id: row.get(0)?,
                        networks: row.get(1)?,
                        at: unix_int(row.get(2)?),
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// Marks the flags the authority of `device_zone` acknowledged, unless a later crossing
    /// raised another flag for the device since.
    pub async fn client_network_flags_reported(
        &self,
        device_zone: String,
        flagged: Vec<FlaggedDevice>,
    ) -> Result<()> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            for flag in flagged {
                transaction.execute(
                    "UPDATE client_network_flags SET reported = 1
                     WHERE device_zone = ?1 AND device_id = ?2 AND flagged_at = ?3",
                    params![device_zone, flag.id, sql_int(flag.at)],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    /// Forgets the networks inactive for a day or more before `now`, the acknowledged flags
    /// raised that long ago, and the flags of any zone still pending after
    /// [`PENDING_FLAG_LIFETIME_SECS`].
    pub async fn prune_client_networks(&self, now: u64) -> Result<Pruned> {
        let cutoff = sql_int(now.saturating_sub(DAY_SECS));
        let pending_cutoff = sql_int(now.saturating_sub(PENDING_FLAG_LIFETIME_SECS));
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let networks = transaction.execute(
                "DELETE FROM client_networks WHERE last_seen <= ?1",
                [cutoff],
            )?;
            transaction.execute(
                "DELETE FROM client_network_flags WHERE reported = 1 AND flagged_at <= ?1",
                [cutoff],
            )?;
            let unreported_flags = transaction.execute(
                "DELETE FROM client_network_flags WHERE flagged_at <= ?1",
                [pending_cutoff],
            )?;
            transaction.commit()?;
            Ok(Pruned {
                networks,
                unreported_flags,
            })
        })
        .await
    }
}

/// What [`Registry::prune_client_networks`] forgot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pruned {
    pub networks: usize,
    /// Flags the authority never acknowledged, so their reviews never happened.
    pub unreported_flags: usize,
}
