//! What the authority keeps against abuse: suspended devices, banned client networks, locations
//! closed to new devices, the abuse events its checks record, and the breaker that pauses
//! automatic suspensions.

use caudra_connect::api::SuspensionReason;
use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};

use super::{
    DAY_SECS, DeviceRecord, HOUR_SECS, Registry, Result, STATE_ISSUED, STATE_REVOKED, device,
    revoke_device, sql_int, unix_int,
};

const PAUSED_KEY: &str = "auto_suspend_paused";
const PAUSED: &str = "1";
/// The newest abuse event when an operator last resumed automatic suspensions; only later
/// events count toward the breaker.
const RESUMED_AFTER_KEY: &str = "auto_suspend_resumed_after";
const EVENT_COLUMNS: &str =
    "id, device_id, name, source, detail, reason, observed_at, action FROM abuse_events";
/// How the detail of a refusal event starts, which tells it from a review event of the cap.
/// Refusal events recorded before review events existed start the same way.
const CAPPED_DETAIL: &str = "client networks capped until ";
const FLAGGED_DETAIL: &str = "client networks reached ";
const FLAGGED_DETAIL_END: &str = " in 24 h";
const LIKE_ANY: &str = "%";
const REASONS: [(SuspensionReason, &str); 6] = [
    (SuspensionReason::Phishing, "phishing"),
    (SuspensionReason::Malware, "malware"),
    (SuspensionReason::C2, "c2"),
    (SuspensionReason::Report, "report"),
    (SuspensionReason::Cap, "cap"),
    (SuspensionReason::Other, "other"),
];

pub fn reason_label(reason: SuspensionReason) -> &'static str {
    REASONS
        .iter()
        .find(|(known, _)| *known == reason)
        .map_or("other", |(_, label)| label)
}

/// The reason `label` names exactly, as an operator types it.
pub fn reason_named(label: &str) -> Option<SuspensionReason> {
    REASONS
        .iter()
        .find(|(_, known)| *known == label)
        .map(|(reason, _)| *reason)
}

/// The reason stored as `label`, [`SuspensionReason::Other`] for one this build does not know.
pub fn parse_reason(label: &str) -> SuspensionReason {
    reason_named(label).unwrap_or(SuspensionReason::Other)
}

/// Who noticed the abuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AbuseSource {
    WebRisk,
    Urlscan,
    Feed,
    /// A relay refused client networks beyond the device's daily cap.
    Cap,
    Operator,
}

impl AbuseSource {
    pub const ALL: [Self; 5] = [
        Self::WebRisk,
        Self::Urlscan,
        Self::Feed,
        Self::Cap,
        Self::Operator,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::WebRisk => "web_risk",
            Self::Urlscan => "urlscan",
            Self::Feed => "feed",
            Self::Cap => "cap",
            Self::Operator => "operator",
        }
    }

    fn named(label: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|source| source.label() == label)
            .unwrap_or(Self::Operator)
    }
}

/// What came of an abuse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AbuseAction {
    Suspended,
    /// Waits for an operator to suspend the device or ignore the event.
    Review,
    Ignored,
}

impl AbuseAction {
    pub const ALL: [Self; 3] = [Self::Suspended, Self::Review, Self::Ignored];

    pub fn label(self) -> &'static str {
        match self {
            Self::Suspended => "suspended",
            Self::Review => "review",
            Self::Ignored => "ignored",
        }
    }

    fn named(label: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|action| action.label() == label)
            .unwrap_or(Self::Review)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbuseEvent {
    pub id: i64,
    pub device_id: String,
    pub name: String,
    pub source: AbuseSource,
    pub detail: String,
    /// The reason a suspension for this event gives.
    pub reason: SuspensionReason,
    pub observed_at: u64,
    pub action: AbuseAction,
}

/// A sign of abuse one of the checks found at a live device.
#[derive(Debug, Clone)]
pub struct Hit {
    pub device: DeviceRecord,
    pub source: AbuseSource,
    pub detail: String,
    pub reason: SuspensionReason,
    /// Whether the sign is strong enough to suspend the device without an operator.
    pub suspend: bool,
    /// What the source calls the sign, such as a scan's id, recorded once per source.
    pub reference: Option<String>,
}

/// What a reported hit did.
#[derive(Debug)]
pub struct Reported {
    pub event: AbuseEvent,
    /// Certificates queued for revocation with the CA.
    pub queued: usize,
    /// True when this hit tripped the breaker that pauses automatic suspensions.
    pub tripped: bool,
    /// True when the hit would have suspended its device but the breaker held it for review.
    pub held: bool,
}

/// What suspending a device did.
#[derive(Debug)]
pub struct Suspension {
    pub device: DeviceRecord,
    pub queued: usize,
    /// The network the device registered from, now banned.
    pub banned: Option<String>,
}

/// A device a relay refused client networks for, and until when it stays capped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CappedDevice {
    pub id: String,
    pub until: u64,
}

/// A device that reached a relay's review threshold of client networks at `at`, and how many
/// networks it counted then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlaggedDevice {
    pub id: String,
    pub networks: u32,
    pub at: u64,
}

/// The detail of the cap event for a device a relay refused client networks for until `until`.
pub(crate) fn capped_detail(until: u64) -> String {
    format!("{CAPPED_DETAIL}{until}")
}

/// The detail of the cap event for a device that reached `networks` client networks.
pub(crate) fn flagged_detail(networks: u32) -> String {
    format!("{FLAGGED_DETAIL}{networks}{FLAGGED_DETAIL_END}")
}

impl Registry {
    /// Revokes the device as [`Registry::revoke`] does and records why, as an operator's event.
    /// With `ban_days`, also bans the network the device registered from for that many days.
    pub async fn suspend(
        &self,
        device: DeviceRecord,
        reason: SuspensionReason,
        note: Option<String>,
        ban_days: Option<u64>,
        now: u64,
    ) -> Result<Suspension> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let note = note.unwrap_or_default();
            let queued = suspend_device(&transaction, &device.id, reason, &note, now)?;
            let banned = match ban_days {
                Some(days) => ban_network(&transaction, &device.id, days, reason, now)?,
                None => None,
            };
            let hit = Hit {
                device,
                source: AbuseSource::Operator,
                detail: note,
                reason,
                suspend: true,
                reference: None,
            };
            insert_event(&transaction, &hit, AbuseAction::Suspended, now)?;
            let device = super::device(&transaction, &hit.device.id)?.unwrap_or(hit.device);
            transaction.commit()?;
            Ok(Suspension {
                device,
                queued,
                banned,
            })
        })
        .await
    }

    /// Lifts the ban of `network`. False when it was not banned.
    pub async fn unban(&self, network: String) -> Result<bool> {
        self.call(move |connection| {
            Ok(
                connection.execute("DELETE FROM banned_networks WHERE network = ?1", [network])?
                    > 0,
            )
        })
        .await
    }

    /// Opens or closes `location` to new devices. Existing devices keep registering and
    /// ordering either way.
    pub async fn set_registrations(&self, location: String, open: bool, now: u64) -> Result<()> {
        self.call(move |connection| {
            match open {
                true => connection.execute(
                    "DELETE FROM closed_registrations WHERE location = ?1",
                    [location],
                )?,
                false => connection.execute(
                    "INSERT OR REPLACE INTO closed_registrations (location, closed) VALUES (?1, ?2)",
                    params![location, sql_int(now)],
                )?,
            };
            Ok(())
        })
        .await
    }

    /// Records `hit` and suspends its device when the hit asks for it, unless automatic
    /// suspensions are paused, or this one would pass `max_per_hour` of them in the last hour,
    /// which pauses them until an operator resumes them. A hit that suspends nothing waits for
    /// review. `None` when the hit was recorded already: its source named it by the same
    /// reference, or it would wait for review beside an open review of the same device and
    /// source.
    pub async fn report(&self, hit: Hit, max_per_hour: u32, now: u64) -> Result<Option<Reported>> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            if let Some(reference) = &hit.reference {
                let recorded: bool = transaction.query_row(
                    "SELECT EXISTS (SELECT 1 FROM abuse_events WHERE source = ?1 AND reference = ?2)",
                    params![hit.source.label(), reference],
                    |row| row.get(0),
                )?;
                if recorded {
                    return Ok(None);
                }
            }
            let live = device(&transaction, &hit.device.id)?.is_some_and(|device| !device.revoked);
            let wanted = hit.suspend && live;
            let was_paused = paused(&transaction)?;
            let held = wanted
                && (was_paused
                    || automatic_suspensions_in_the_last_hour(&transaction, now)? >= max_per_hour);
            let tripped = held && !was_paused;
            let action = match wanted && !held {
                true => AbuseAction::Suspended,
                false => AbuseAction::Review,
            };
            if action == AbuseAction::Review && !tripped && open_review(&transaction, &hit)? {
                return Ok(None);
            }
            if tripped {
                transaction.execute(
                    "INSERT OR REPLACE INTO abuse_state (key, value) VALUES (?1, ?2)",
                    params![PAUSED_KEY, PAUSED],
                )?;
            }
            let queued = match action {
                AbuseAction::Suspended => {
                    suspend_device(&transaction, &hit.device.id, hit.reason, &hit.detail, now)?
                }
                AbuseAction::Review | AbuseAction::Ignored => 0,
            };
            let event = insert_event(&transaction, &hit, action, now)?;
            transaction.commit()?;
            Ok(Some(Reported {
                event,
                queued,
                tripped,
                held,
            }))
        })
        .await
    }

    /// The events observed since `since`, oldest first, or only those waiting for review.
    pub async fn abuse_events(&self, pending: bool, since: u64) -> Result<Vec<AbuseEvent>> {
        self.call(move |connection| {
            Ok(connection
                .prepare(&format!(
                    "SELECT {EVENT_COLUMNS} WHERE observed_at >= ?1 AND (?2 = 0 OR action = ?3)
                     ORDER BY id"
                ))?
                .query_map(
                    params![sql_int(since), pending, AbuseAction::Review.label()],
                    event_row,
                )?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// Ends the review of event `id`: suspends its device for the event's reason, or ignores
    /// it, as it does when the device is no longer live. An operator's decision never counts
    /// toward the breaker. `None` when no event has that id.
    pub async fn resolve_abuse(
        &self,
        id: i64,
        suspend: bool,
        now: u64,
    ) -> Result<Option<Reported>> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let Some(mut event) = transaction
                .query_row(
                    &format!("SELECT {EVENT_COLUMNS} WHERE id = ?1"),
                    [id],
                    event_row,
                )
                .optional()?
            else {
                return Ok(None);
            };
            let live =
                device(&transaction, &event.device_id)?.is_some_and(|device| !device.revoked);
            let queued = match suspend && live {
                true => suspend_device(
                    &transaction,
                    &event.device_id,
                    event.reason,
                    &event.detail,
                    now,
                )?,
                false => 0,
            };
            event.action = match suspend && live {
                true => AbuseAction::Suspended,
                false => AbuseAction::Ignored,
            };
            transaction.execute(
                "UPDATE abuse_events SET action = ?2, resolved_at = ?3 WHERE id = ?1",
                params![id, event.action.label(), sql_int(now)],
            )?;
            transaction.commit()?;
            Ok(Some(Reported {
                event,
                queued,
                tripped: false,
                held: false,
            }))
        })
        .await
    }

    pub async fn auto_suspend_paused(&self) -> Result<bool> {
        self.call(|connection| paused(&connection.transaction()?))
            .await
    }

    /// Lets the checks suspend devices again, counting toward the breaker only the events
    /// recorded after this. False when they were not paused.
    pub async fn resume_auto_suspend(&self) -> Result<bool> {
        self.call(|connection| {
            let transaction = connection.transaction()?;
            let resumed =
                transaction.execute("DELETE FROM abuse_state WHERE key = ?1", [PAUSED_KEY])? > 0;
            let newest: i64 = transaction.query_row(
                "SELECT COALESCE(MAX(id), 0) FROM abuse_events",
                [],
                |row| row.get(0),
            )?;
            transaction.execute(
                "INSERT OR REPLACE INTO abuse_state (key, value) VALUES (?1, ?2)",
                params![RESUMED_AFTER_KEY, newest.to_string()],
            )?;
            transaction.commit()?;
            Ok(resumed)
        })
        .await
    }

    pub async fn abuse_state(&self, key: &'static str) -> Result<Option<String>> {
        self.call(move |connection| {
            Ok(connection
                .query_row(
                    "SELECT value FROM abuse_state WHERE key = ?1",
                    [key],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
    }

    pub async fn set_abuse_state(&self, key: &'static str, value: String) -> Result<()> {
        self.call(move |connection| {
            connection.execute(
                "INSERT OR REPLACE INTO abuse_state (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn clear_abuse_state(&self, key: &'static str) -> Result<()> {
        self.call(move |connection| {
            connection.execute("DELETE FROM abuse_state WHERE key = ?1", [key])?;
            Ok(())
        })
        .await
    }

    /// Marks the live devices of `location` among `capped` capped until their time, and
    /// records a review event for each that got no refusal event in the last day. Returns those
    /// events.
    pub async fn record_caps(
        &self,
        capped: Vec<CappedDevice>,
        location: String,
        now: u64,
    ) -> Result<Vec<AbuseEvent>> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let refusals = format!("{CAPPED_DETAIL}{LIKE_ANY}");
            let mut events = Vec::new();
            for capped in capped {
                let marked = transaction.execute(
                    "UPDATE devices SET capped_until = ?2
                     WHERE id = ?1 AND location = ?3 AND revoked = 0",
                    params![capped.id, sql_int(capped.until), location],
                )?;
                if marked == 0 {
                    continue;
                }
                events.extend(cap_event(
                    &transaction,
                    &capped.id,
                    capped_detail(capped.until),
                    Some(&refusals),
                    now,
                )?);
            }
            transaction.commit()?;
            Ok(events)
        })
        .await
    }

    /// Records a review event for each live device of `location` among `flagged` that got no
    /// cap event in the last day. Returns those events, and the ids of the flagged devices of
    /// `location`, whose flags need no further report.
    pub async fn record_flags(
        &self,
        flagged: Vec<FlaggedDevice>,
        location: String,
        now: u64,
    ) -> Result<(Vec<AbuseEvent>, Vec<String>)> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let mut events = Vec::new();
            let mut recorded = Vec::new();
            for flagged in flagged {
                let revoked: Option<bool> = transaction
                    .query_row(
                        "SELECT revoked FROM devices WHERE id = ?1 AND location = ?2",
                        params![flagged.id, location],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(revoked) = revoked else {
                    continue;
                };
                if !revoked {
                    events.extend(cap_event(
                        &transaction,
                        &flagged.id,
                        flagged_detail(flagged.networks),
                        None,
                        now,
                    )?);
                }
                recorded.push(flagged.id);
            }
            transaction.commit()?;
            Ok((events, recorded))
        })
        .await
    }

    /// Up to `limit` live devices with an issued certificate due for a Web Risk lookup, least
    /// recently looked up first: `every` seconds after the last lookup, and once each of
    /// `after_issuance` seconds past the device's first certificate.
    pub async fn web_risk_due(
        &self,
        now: u64,
        every: u64,
        after_issuance: [u64; 2],
        limit: usize,
    ) -> Result<Vec<DeviceRecord>> {
        self.call(move |connection| {
            let [first_mark, second_mark] = after_issuance.map(sql_int);
            let ids: Vec<String> = connection
                .prepare(
                    "SELECT devices.id FROM devices JOIN (
                         SELECT device, MIN(created) AS first FROM certificates
                         WHERE state IN (?2, ?3) GROUP BY device
                     ) AS issued ON issued.device = devices.id
                     WHERE devices.revoked = 0
                     AND EXISTS (SELECT 1 FROM certificates
                         WHERE device = devices.id AND state = ?2)
                     AND (COALESCE(web_risk_checked, first) + ?4 <= ?1
                         OR (COALESCE(web_risk_checked, first) < first + ?5 AND first + ?5 <= ?1)
                         OR (COALESCE(web_risk_checked, first) < first + ?6 AND first + ?6 <= ?1))
                     ORDER BY COALESCE(web_risk_checked, 0), devices.id LIMIT ?7",
                )?
                .query_map(
                    params![
                        sql_int(now),
                        STATE_ISSUED,
                        STATE_REVOKED,
                        sql_int(every),
                        first_mark,
                        second_mark,
                        i64::try_from(limit).unwrap_or(i64::MAX)
                    ],
                    |row| row.get(0),
                )?
                .collect::<rusqlite::Result<_>>()?;
            ids.iter()
                .filter_map(|id| device(connection, id).transpose())
                .collect()
        })
        .await
    }

    pub async fn web_risk_checked(&self, id: String, now: u64) -> Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE devices SET web_risk_checked = ?2 WHERE id = ?1",
                params![id, sql_int(now)],
            )?;
            Ok(())
        })
        .await
    }
}

fn suspend_device(
    transaction: &Transaction<'_>,
    id: &str,
    reason: SuspensionReason,
    note: &str,
    now: u64,
) -> Result<usize> {
    let queued = revoke_device(transaction, id, sql_int(now))?;
    transaction.execute(
        "UPDATE devices SET suspended_reason = ?2, suspended_note = ?3, suspended_at = ?4
         WHERE id = ?1",
        params![id, reason_label(reason), note, sql_int(now)],
    )?;
    Ok(queued)
}

/// Bans the network device `id` registered from for `days`, returning it.
fn ban_network(
    transaction: &Transaction<'_>,
    id: &str,
    days: u64,
    reason: SuspensionReason,
    now: u64,
) -> Result<Option<String>> {
    let network: Option<String> = transaction
        .query_row("SELECT network FROM devices WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?
        .flatten();
    if let Some(network) = &network {
        let until = now.saturating_add(days.saturating_mul(DAY_SECS));
        transaction.execute(
            "INSERT OR REPLACE INTO banned_networks (network, until, reason) VALUES (?1, ?2, ?3)",
            params![network, sql_int(until), reason_label(reason)],
        )?;
    }
    Ok(network)
}

fn paused(transaction: &Transaction<'_>) -> Result<bool> {
    Ok(transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM abuse_state WHERE key = ?1)",
        [PAUSED_KEY],
        |row| row.get(0),
    )?)
}

/// Automatic suspensions in the hour before `now` recorded after the last resume. Operators'
/// suspensions and resolutions never count.
fn automatic_suspensions_in_the_last_hour(transaction: &Transaction<'_>, now: u64) -> Result<u32> {
    let resumed_after = transaction
        .query_row(
            "SELECT value FROM abuse_state WHERE key = ?1",
            [RESUMED_AFTER_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or_default();
    Ok(transaction.query_row(
        "SELECT COUNT(*) FROM abuse_events
         WHERE action = ?1 AND source != ?2 AND resolved_at IS NULL AND observed_at > ?3
         AND id > ?4",
        params![
            AbuseAction::Suspended.label(),
            AbuseSource::Operator.label(),
            sql_int(now.saturating_sub(HOUR_SECS)),
            resumed_after
        ],
        |row| row.get(0),
    )?)
}

/// Whether an event of the hit's device and source still waits for review.
fn open_review(transaction: &Transaction<'_>, hit: &Hit) -> Result<bool> {
    Ok(transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM abuse_events
         WHERE device_id = ?1 AND source = ?2 AND action = ?3)",
        params![
            hit.device.id,
            hit.source.label(),
            AbuseAction::Review.label()
        ],
        |row| row.get(0),
    )?)
}

/// Records a cap event for review with `detail` for device `id`, unless the device got a cap
/// event in the last day whose detail matches the `covered_by` pattern, or any cap event in
/// that day without one.
fn cap_event(
    transaction: &Transaction<'_>,
    id: &str,
    detail: String,
    covered_by: Option<&str>,
    now: u64,
) -> Result<Option<AbuseEvent>> {
    let covered: bool = transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM abuse_events
         WHERE device_id = ?1 AND source = ?2 AND observed_at > ?3
         AND (?4 IS NULL OR detail LIKE ?4))",
        params![
            id,
            AbuseSource::Cap.label(),
            sql_int(now.saturating_sub(DAY_SECS)),
            covered_by
        ],
        |row| row.get(0),
    )?;
    if covered {
        return Ok(None);
    }
    let Some(device) = device(transaction, id)? else {
        return Ok(None);
    };
    let hit = Hit {
        device,
        source: AbuseSource::Cap,
        detail,
        reason: SuspensionReason::Cap,
        suspend: false,
        reference: None,
    };
    insert_event(transaction, &hit, AbuseAction::Review, now).map(Some)
}

fn insert_event(
    transaction: &Transaction<'_>,
    hit: &Hit,
    action: AbuseAction,
    now: u64,
) -> Result<AbuseEvent> {
    transaction.execute(
        "INSERT INTO abuse_events
         (device_id, name, source, detail, reason, observed_at, action, reference)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            hit.device.id,
            hit.device.name,
            hit.source.label(),
            hit.detail,
            reason_label(hit.reason),
            sql_int(now),
            action.label(),
            hit.reference
        ],
    )?;
    Ok(AbuseEvent {
        id: transaction.last_insert_rowid(),
        device_id: hit.device.id.clone(),
        name: hit.device.name.clone(),
        source: hit.source,
        detail: hit.detail.clone(),
        reason: hit.reason,
        observed_at: now,
        action,
    })
}

fn event_row(row: &Row<'_>) -> rusqlite::Result<AbuseEvent> {
    Ok(AbuseEvent {
        id: row.get(0)?,
        device_id: row.get(1)?,
        name: row.get(2)?,
        source: AbuseSource::named(&row.get::<_, String>(3)?),
        detail: row.get(4)?,
        reason: parse_reason(&row.get::<_, String>(5)?),
        observed_at: unix_int(row.get(6)?),
        action: AbuseAction::named(&row.get::<_, String>(7)?),
    })
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use caudra_connect::{DeviceKey, PublicKey, api::SuspensionReason};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        AbuseAction, AbuseEvent, AbuseSource, CappedDevice, FlaggedDevice, HOUR_SECS, Hit,
        Reported, capped_detail, flagged_detail,
    };
    use crate::{
        registry::{
            DAY_SECS, DeviceRecord, Registrant, RegistrationLimits, Registry, RegistryError, Work,
            WorkNonce,
        },
        throttle::ClientKey,
    };

    const DB_FILE: &str = "issuer.db";
    const NOW: u64 = 1_700_000_000;
    const LIMITS: RegistrationLimits = RegistrationLimits {
        per_ip: 100,
        total: 100,
    };
    const CLIENT: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);
    const OTHER_CLIENT: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 8);
    const NO_LOCATION: &str = "";
    const EU: &str = "eu";
    const US: &str = "us";
    const NONCE: &str = "sealed-nonce";
    const BAN_DAYS: u64 = 2;
    const MAX_PER_HOUR: u32 = 2;
    const NOTE: &str = "reported by a registrar";
    const DETAIL: &str = "https://quiet-otter-7f3k.d.caudra.net/login";
    const SCAN_ID: &str = "0193a1b2-scan";
    const OTHER_SCAN_ID: &str = "0193a1b3-scan";
    const FLAGGED_NETWORKS: u32 = 32;

    fn registry() -> (TempDir, Registry) {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        (directory, registry)
    }

    fn client(ip: Ipv4Addr) -> ClientKey {
        ClientKey::new(IpAddr::V4(ip))
    }

    async fn register(
        registry: &Registry,
        location: &str,
        from: Ipv4Addr,
        work: Work,
        now: u64,
    ) -> Result<DeviceRecord, RegistryError> {
        registry
            .register(
                DeviceKey::generate().unwrap().public_key().into(),
                location.into(),
                client(from),
                LIMITS,
                work,
                now,
            )
            .await
    }

    async fn device(registry: &Registry) -> DeviceRecord {
        register(registry, NO_LOCATION, CLIENT, Work::Exempt, NOW)
            .await
            .unwrap()
    }

    fn nonce() -> WorkNonce {
        WorkNonce {
            nonce: NONCE.into(),
            expires: NOW + HOUR_SECS,
        }
    }

    fn hit(device: DeviceRecord, suspend: bool) -> Hit {
        Hit {
            device,
            source: AbuseSource::Urlscan,
            detail: DETAIL.into(),
            reason: SuspensionReason::Phishing,
            suspend,
            reference: None,
        }
    }

    async fn check(registry: &Registry, location: &str, from: Ipv4Addr, now: u64) -> Registrant {
        registry
            .check_registration(
                DeviceKey::generate().unwrap().public_key().device_id(),
                location.into(),
                client(from),
                LIMITS,
                now,
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_nonce_registers_one_device() {
        let (_directory, registry) = registry();
        register(&registry, NO_LOCATION, CLIENT, Work::Spent(nonce()), NOW)
            .await
            .unwrap();
        assert!(matches!(
            register(&registry, NO_LOCATION, CLIENT, Work::Spent(nonce()), NOW).await,
            Err(RegistryError::NonceUsed)
        ));
        registry.expire(0, NOW + HOUR_SECS).await.unwrap();
        register(
            &registry,
            NO_LOCATION,
            CLIENT,
            Work::Spent(nonce()),
            NOW + HOUR_SECS,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn without_work_only_a_device_the_registry_holds_registers_again() {
        let (_directory, registry) = registry();
        let held = device(&registry).await;
        let again = |public_key: PublicKey| {
            registry.register(
                public_key.into(),
                NO_LOCATION.into(),
                client(CLIENT),
                LIMITS,
                Work::Missing,
                NOW,
            )
        };
        assert_eq!(again(held.public_key.clone()).await.unwrap().id, held.id);
        registry.expire(NOW + 1, NOW + 1).await.unwrap();

        assert!(matches!(
            again(held.public_key.clone()).await,
            Err(RegistryError::WorkRequired)
        ));
        assert!(matches!(
            again(DeviceKey::generate().unwrap().public_key()).await,
            Err(RegistryError::WorkRequired)
        ));
        assert_eq!(registry.device(held.id).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_suspension_revokes_records_why_and_outlives_expiry() {
        let (_directory, registry) = registry();
        let device = device(&registry).await;
        let suspension = registry
            .suspend(
                device.clone(),
                SuspensionReason::C2,
                Some(NOTE.into()),
                None,
                NOW,
            )
            .await
            .unwrap();
        assert!(suspension.device.revoked);
        assert_eq!(suspension.device.suspended, Some(SuspensionReason::C2));
        assert_eq!(suspension.banned, None);
        registry
            .expire(NOW + DAY_SECS, NOW + DAY_SECS)
            .await
            .unwrap();
        let kept = registry.device(device.id.clone()).await.unwrap().unwrap();
        assert_eq!(kept.suspended, Some(SuspensionReason::C2));
        let events = registry.abuse_events(false, 0).await.unwrap();
        assert_eq!(
            (
                events[0].source,
                events[0].action,
                events[0].detail.as_str()
            ),
            (AbuseSource::Operator, AbuseAction::Suspended, NOTE)
        );
    }

    #[tokio::test]
    async fn a_banned_network_registers_nothing_until_the_ban_ends_or_is_lifted() {
        let (_directory, registry) = registry();
        let device = device(&registry).await;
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
        let network = suspension.banned.unwrap();
        assert_eq!(network, CLIENT.to_string());
        assert!(matches!(
            register(&registry, NO_LOCATION, CLIENT, Work::Exempt, NOW).await,
            Err(RegistryError::Banned)
        ));
        register(&registry, NO_LOCATION, OTHER_CLIENT, Work::Exempt, NOW)
            .await
            .unwrap();
        let ended = NOW + BAN_DAYS * DAY_SECS;
        assert!(matches!(
            check(&registry, NO_LOCATION, CLIENT, ended).await,
            Registrant::New
        ));
        assert!(registry.unban(network.clone()).await.unwrap());
        assert!(!registry.unban(network).await.unwrap());
        register(&registry, NO_LOCATION, CLIENT, Work::Exempt, NOW)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_closed_location_takes_no_new_device_but_keeps_its_own() {
        let (_directory, registry) = registry();
        let european = register(&registry, EU, CLIENT, Work::Exempt, NOW)
            .await
            .unwrap();
        registry
            .set_registrations(EU.into(), false, NOW)
            .await
            .unwrap();
        assert!(matches!(
            register(&registry, EU, CLIENT, Work::Exempt, NOW).await,
            Err(RegistryError::RegistrationClosed)
        ));
        register(&registry, US, CLIENT, Work::Exempt, NOW)
            .await
            .unwrap();
        let again = registry
            .register(
                european.public_key.clone().into(),
                EU.into(),
                client(CLIENT),
                LIMITS,
                Work::Exempt,
                NOW,
            )
            .await
            .unwrap();
        assert_eq!(again.id, european.id);
        registry
            .set_registrations(EU.into(), true, NOW)
            .await
            .unwrap();
        register(&registry, EU, CLIENT, Work::Exempt, NOW)
            .await
            .unwrap();
    }

    async fn report(registry: &Registry, hit: Hit, now: u64) -> Reported {
        registry
            .report(hit, MAX_PER_HOUR, now)
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn the_breaker_pauses_automatic_suspensions_until_resumed() {
        let (_directory, registry) = registry();
        for _ in 0..MAX_PER_HOUR {
            let reported = report(&registry, hit(device(&registry).await, true), NOW).await;
            assert_eq!(reported.event.action, AbuseAction::Suspended);
        }
        let tripping = report(&registry, hit(device(&registry).await, true), NOW).await;
        assert!(tripping.tripped && tripping.held);
        assert_eq!(tripping.event.action, AbuseAction::Review);
        assert!(registry.auto_suspend_paused().await.unwrap());
        let held = report(
            &registry,
            hit(device(&registry).await, true),
            NOW + 2 * HOUR_SECS,
        )
        .await;
        assert_eq!(
            (held.event.action, held.tripped, held.held),
            (AbuseAction::Review, false, true)
        );

        assert!(registry.resume_auto_suspend().await.unwrap());
        assert!(!registry.auto_suspend_paused().await.unwrap());
        let resumed = report(&registry, hit(device(&registry).await, true), NOW).await;
        assert_eq!(
            (resumed.event.action, resumed.held),
            (AbuseAction::Suspended, false)
        );
        assert_eq!(registry.abuse_events(true, 0).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn an_operators_decisions_never_count_toward_the_breaker() {
        let (_directory, registry) = registry();
        for _ in 0..MAX_PER_HOUR {
            let review = report(&registry, hit(device(&registry).await, false), NOW).await;
            registry
                .resolve_abuse(review.event.id, true, NOW)
                .await
                .unwrap()
                .unwrap();
            registry
                .suspend(
                    device(&registry).await,
                    SuspensionReason::Report,
                    None,
                    None,
                    NOW,
                )
                .await
                .unwrap();
        }
        let automatic = report(&registry, hit(device(&registry).await, true), NOW).await;
        assert_eq!(automatic.event.action, AbuseAction::Suspended);
    }

    #[tokio::test]
    async fn a_hit_already_recorded_or_beside_an_open_review_records_nothing() {
        let (_directory, registry) = registry();
        let device = device(&registry).await;
        let scan = Hit {
            reference: Some(SCAN_ID.into()),
            ..hit(device.clone(), false)
        };
        report(&registry, scan.clone(), NOW).await;
        assert!(
            registry
                .report(scan, MAX_PER_HOUR, NOW)
                .await
                .unwrap()
                .is_none()
        );
        let again = Hit {
            reference: Some(OTHER_SCAN_ID.into()),
            ..hit(device.clone(), false)
        };
        assert!(
            registry
                .report(again, MAX_PER_HOUR, NOW)
                .await
                .unwrap()
                .is_none()
        );
        let other_source = Hit {
            source: AbuseSource::Feed,
            ..hit(device, false)
        };
        report(&registry, other_source, NOW).await;
        assert_eq!(registry.abuse_events(true, 0).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn resolving_the_review_of_a_device_no_longer_live_ignores_it() {
        let (_directory, registry) = registry();
        let device = device(&registry).await;
        let review = report(&registry, hit(device.clone(), false), NOW).await;
        registry.expire(NOW + 1, NOW + 1).await.unwrap();

        let resolved = registry
            .resolve_abuse(review.event.id, true, NOW + 1)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            (resolved.event.action, resolved.queued),
            (AbuseAction::Ignored, 0)
        );
    }

    #[test_case(true, AbuseAction::Suspended ; "suspend")]
    #[test_case(false, AbuseAction::Ignored ; "ignore")]
    #[tokio::test]
    async fn a_review_ends_in_a_suspension_or_nothing(suspend: bool, action: AbuseAction) {
        let (_directory, registry) = registry();
        let device = device(&registry).await;
        let review = report(&registry, hit(device.clone(), false), NOW).await;
        assert_eq!(review.event.action, AbuseAction::Review);
        let resolved = registry
            .resolve_abuse(review.event.id, suspend, NOW)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolved.event.action, action);
        let after = registry.device(device.id).await.unwrap().unwrap();
        assert_eq!(after.revoked, suspend);
        assert_eq!(
            after.suspended,
            suspend.then_some(SuspensionReason::Phishing)
        );
        assert!(registry.abuse_events(true, 0).await.unwrap().is_empty());
        assert!(
            registry
                .resolve_abuse(i64::MAX, suspend, NOW)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_cap_marks_the_device_and_asks_for_review_once_a_day() {
        let (_directory, registry) = registry();
        let european = register(&registry, EU, CLIENT, Work::Exempt, NOW)
            .await
            .unwrap();
        let capped = |until| {
            vec![CappedDevice {
                id: european.id.clone(),
                until,
            }]
        };
        let until = NOW + DAY_SECS;
        assert!(
            registry
                .record_caps(capped(until), US.into(), NOW)
                .await
                .unwrap()
                .is_empty()
        );
        let events = registry
            .record_caps(capped(until), EU.into(), NOW)
            .await
            .unwrap();
        assert_eq!(
            (events.len(), events[0].source, events[0].action),
            (1, AbuseSource::Cap, AbuseAction::Review)
        );
        let later = until + HOUR_SECS;
        assert!(
            registry
                .record_caps(capped(later), EU.into(), NOW + HOUR_SECS)
                .await
                .unwrap()
                .is_empty()
        );
        let marked = registry.device(european.id.clone()).await.unwrap().unwrap();
        assert_eq!(marked.capped_until, Some(later));
        assert_eq!(
            registry
                .record_caps(capped(later), EU.into(), NOW + DAY_SECS + 1)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn a_review_threshold_asks_for_review_once_a_day_and_never_hides_a_refusal() {
        let (_directory, registry) = registry();
        let european = register(&registry, EU, CLIENT, Work::Exempt, NOW)
            .await
            .unwrap();
        let flagged = || {
            vec![FlaggedDevice {
                id: european.id.clone(),
                networks: FLAGGED_NETWORKS,
                at: NOW,
            }]
        };
        let until = NOW + DAY_SECS;
        let capped = vec![CappedDevice {
            id: european.id.clone(),
            until,
        }];
        let details = |events: Vec<AbuseEvent>| {
            events
                .into_iter()
                .map(|event| (event.source, event.action, event.detail))
                .collect::<Vec<_>>()
        };
        let reviewed = |detail: String| vec![(AbuseSource::Cap, AbuseAction::Review, detail)];
        let flagged_once = reviewed(flagged_detail(FLAGGED_NETWORKS));

        let record = |location: &str, now| {
            let recorded = registry.record_flags(flagged(), location.into(), now);
            async move {
                let (events, devices) = recorded.await.unwrap();
                (details(events), devices)
            }
        };
        let own = vec![european.id.clone()];

        assert_eq!(record(US, NOW).await, (Vec::new(), Vec::new()));
        assert_eq!(record(EU, NOW).await, (flagged_once.clone(), own.clone()));
        assert_eq!(record(EU, NOW + HOUR_SECS).await, (Vec::new(), own.clone()));
        let refused = registry
            .record_caps(capped, EU.into(), NOW + HOUR_SECS)
            .await;
        assert_eq!(details(refused.unwrap()), reviewed(capped_detail(until)));
        assert_eq!(
            record(EU, NOW + DAY_SECS + 1).await,
            (Vec::new(), own.clone())
        );
        assert_eq!(
            record(EU, NOW + HOUR_SECS + DAY_SECS + 1).await,
            (flagged_once, own.clone())
        );

        let after_a_day_more = NOW + HOUR_SECS + 2 * DAY_SECS + 2;
        registry
            .revoke(european.id.clone(), after_a_day_more)
            .await
            .unwrap();
        assert_eq!(record(EU, after_a_day_more).await, (Vec::new(), own));
    }
}
