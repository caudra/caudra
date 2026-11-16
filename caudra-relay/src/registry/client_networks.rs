//! The client networks a relay admitted to each device and when each was last active, each kept
//! only as a keyed hash of the network, so the relay's database holds no client address.

use rusqlite::{OptionalExtension, params};

use super::{DAY_SECS, HOUR_SECS, Registry, Result, sql_int, unix_int};

/// How stale a network's last activity may get before an admission writes it again.
pub const CLIENT_NETWORK_REFRESH_SECS: u64 = HOUR_SECS;
const REFRESH: &str =
    "UPDATE client_networks SET last_seen = ?3 WHERE device_id = ?1 AND network_mac = ?2";

/// Whether a device takes a client network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkAdmission {
    /// The network counts for the device, last active at `last_seen` as stored.
    Admitted { last_seen: u64 },
    /// The device counts as many networks as it may, `counted` with when each was last active,
    /// until `until`, when the least recently active of them falls out of the window unless it
    /// is active again before then.
    Capped {
        until: u64,
        counted: Vec<(String, u64)>,
    },
}

impl Registry {
    /// Admits the network `mac` names to `device` when it was active for the device in the
    /// last day, writing its activity again once that is [`CLIENT_NETWORK_REFRESH_SECS`] old,
    /// or records it when the device counts fewer than `cap` networks active in that day.
    pub async fn admit_client_network(
        &self,
        device: String,
        mac: String,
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
            let counted: Vec<(String, u64)> = transaction
                .prepare(
                    "SELECT network_mac, last_seen FROM client_networks
                     WHERE device_id = ?1 AND last_seen > ?2",
                )?
                .query_map(params![device, since], |row| {
                    Ok((row.get(0)?, unix_int(row.get(1)?)))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if counted.len() >= usize::try_from(cap).unwrap_or(usize::MAX) {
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
            transaction.commit()?;
            Ok(NetworkAdmission::Admitted { last_seen: now })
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

    /// Forgets the networks inactive for a day or more before `now`. Returns how many.
    pub async fn prune_client_networks(&self, now: u64) -> Result<usize> {
        let cutoff = sql_int(now.saturating_sub(DAY_SECS));
        self.call(move |connection| {
            Ok(connection.execute(
                "DELETE FROM client_networks WHERE last_seen <= ?1",
                [cutoff],
            )?)
        })
        .await
    }
}
