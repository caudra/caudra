//! Owner-facing history. Summaries never load message bodies, credentials,
//! routes or live session metadata. Only an explicit read changes the mailbox.

use super::{
    BROADCAST, DELIVERY_COLUMNS, DIRECT, DeliveryRecord, MessageLog, MessageLogError, TOPIC,
    delivery_record, row_u64, sql_ms,
};
use crate::id::SpaceId;
use crate::spaces::{GENERAL, scoped};
use rusqlite::types::{ToSql, Type};
use rusqlite::{OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::ops::Deref;

/// Reserved by the hub, never taken from an untrusted sender or label.
pub const OWNER_SESSION: &str = "hub:owner";
const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 200;
const WORK: &str = "work";
const SKIPPED: &str = "skipped";

// A delivery and its message commit together. Their presence, not a later
// receipt or any particular delivery status, puts a reply in the mailbox.
const INCOMING: &str =
    "SELECT d.seq FROM deliveries d JOIN messages incoming ON incoming.seq = d.seq
    WHERE d.recipient_session = ?1 AND incoming.kind = 'direct' AND incoming.sender_session <> ?1";
const SUMMARY: &str = "m.seq, m.created_ms, m.kind, m.topic, m.sender_name, m.sender_session,
    m.sender_handle, m.sender_node, m.sender_node_label, m.root_seq, m.parent_seq,
    (SELECT COUNT(*) FROM messages r WHERE r.root_seq = m.seq), m.skipped,
    (SELECT json_group_array(status) FROM (
        SELECT status FROM deliveries WHERE seq = m.seq
        UNION SELECT state FROM group_work WHERE seq = m.seq
        UNION SELECT 'skipped' WHERE m.skipped > 0)),
    m.kind = 'direct' AND m.sender_session <> ?1
        AND EXISTS (SELECT 1 FROM deliveries WHERE seq = m.seq AND recipient_session = ?1)
        AND NOT EXISTS (SELECT 1 FROM owner_message_reads WHERE seq = m.seq)";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivityFilter {
    pub before: Option<i64>,
    pub limit: Option<usize>,
    pub topic: Option<String>,
    /// `work` selects messages with related work without changing their kind.
    pub kind: Option<String>,
    pub status: Option<String>,
    pub session: Option<String>,
    /// Historical sender or recipient node. A missing attestation does not imply local.
    pub node: Option<String>,
    /// The space of the sender, of a recipient or of the topic. A party without
    /// one is in General.
    pub space: Option<SpaceId>,
    /// Inclusive lower bound on creation time, in milliseconds.
    pub since: Option<u64>,
    pub mailbox: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityPage {
    pub items: Vec<Activity>,
    pub next: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub seq: i64,
    pub created_ms: u64,
    pub kind: String,
    pub topic: Option<String>,
    pub sender: String,
    pub sender_session: String,
    pub sender_handle: Option<String>,
    pub node: Option<String>,
    pub node_label: Option<String>,
    pub root_seq: Option<i64>,
    pub parent_seq: Option<i64>,
    pub replies: u64,
    pub skipped: u64,
    /// Distinct delivery outcomes and group work states, including skipped fan-out.
    pub statuses: Vec<String>,
    pub unread: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trace {
    pub message: Activity,
    pub text: String,
    pub deliveries: Vec<TraceDelivery>,
    /// Root and replies, oldest first; empty for non-topic messages.
    pub thread: Vec<Activity>,
    pub work: Vec<TraceWork>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceDelivery {
    #[serde(flatten)]
    pub delivery: DeliveryRecord,
    pub recipient_node: Option<String>,
}

impl Deref for TraceDelivery {
    type Target = DeliveryRecord;

    fn deref(&self) -> &Self::Target {
        &self.delivery
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceWork {
    pub name: String,
    pub group: String,
    pub state: String,
}

impl MessageLog {
    /// Newest first, using the last returned sequence as the exclusive cursor.
    pub fn activity(&self, filter: &ActivityFilter) -> Result<ActivityPage, MessageLogError> {
        let limit = filter.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
        let take = i64::try_from(limit + 1).map_err(|_| MessageLogError::Invalid("limit"))?;
        let since = filter.since.map(sql_ms).transpose()?;
        let space = filter
            .space
            .map(|space| [GENERAL.to_string(), space.to_string(), scoped(space, "")]);
        let mut values: Vec<&dyn ToSql> = vec![&OWNER_SESSION];
        let mut sql = format!("SELECT {SUMMARY} FROM messages m WHERE 1");
        if filter.mailbox {
            sql.push_str(&format!(" AND m.seq IN (SELECT seq FROM messages WHERE sender_session = ?1 UNION ALL {INCOMING})"));
        }
        if let Some(before) = &filter.before {
            sql.push_str(" AND m.seq < ?");
            values.push(before);
        }
        if let Some(since) = &since {
            sql.push_str(" AND m.created_ms >= ?");
            values.push(since);
        }
        if let Some(topic) = &filter.topic {
            sql.push_str(" AND m.topic = ?");
            values.push(topic);
        }
        if let Some(node) = &filter.node {
            sql.push_str(
                " AND m.seq IN (SELECT seq FROM messages WHERE sender_node = ?
                UNION ALL SELECT seq FROM deliveries WHERE recipient_node = ?)",
            );
            values.extend([node as &dyn ToSql; 2]);
        }
        if let Some([general, space, topics]) = &space {
            sql.push_str(
                " AND (coalesce(m.space_id, ?) = ?
                OR EXISTS (SELECT 1 FROM deliveries d
                    WHERE d.seq = m.seq AND coalesce(d.space_id, ?) = ?)
                OR substr(m.topic, 1, instr(m.topic, '/')) = ?)",
            );
            values.extend([general as &dyn ToSql, space, general, space, topics]);
        }
        if let Some(kind) = &filter.kind {
            match kind.as_str() {
                DIRECT | TOPIC | BROADCAST => {
                    sql.push_str(" AND m.kind = ?");
                    values.push(kind);
                }
                WORK => sql.push_str(" AND m.seq IN (SELECT seq FROM group_work)"),
                _ => return Err(MessageLogError::Invalid("kind")),
            }
        }
        if let Some(session) = &filter.session {
            sql.push_str(
                " AND m.seq IN (SELECT seq FROM messages WHERE sender_session = ?
                UNION ALL SELECT seq FROM deliveries WHERE recipient_session = ?
                UNION ALL SELECT w.seq FROM work_attempts a JOIN group_work w ON w.id = a.work_id
                    WHERE a.owner_session = ?)",
            );
            values.extend([session as &dyn ToSql; 3]);
        }
        if let Some(status) = &filter.status {
            if status == SKIPPED {
                sql.push_str(" AND (m.skipped > 0 OR m.seq IN (SELECT seq FROM deliveries WHERE status = ?))");
                values.push(status);
            } else {
                sql.push_str(
                    " AND m.seq IN (SELECT seq FROM deliveries WHERE status = ?
                    UNION ALL SELECT seq FROM group_work WHERE state = ?)",
                );
                values.extend([status as &dyn ToSql; 2]);
            }
        }
        sql.push_str(" ORDER BY m.seq DESC LIMIT ?");
        values.push(&take);
        let mut statement = self.database.connection().prepare(&sql)?;
        let mut items = statement
            .query_map(params_from_iter(values), summary)?
            .collect::<Result<Vec<_>, _>>()?;
        let next = if items.len() > limit {
            items.pop();
            items.last().map(|message| message.seq)
        } else {
            None
        };
        Ok(ActivityPage { items, next })
    }

    /// One read snapshot, so retention or a concurrent receipt cannot leave
    /// the body, outcomes and thread referring to different history versions.
    pub fn trace(&self, seq: i64) -> Result<Option<Trace>, MessageLogError> {
        let snapshot = self.database.connection().unchecked_transaction()?;
        let Some((message, text)) = snapshot
            .query_row(
                &format!("SELECT {SUMMARY}, m.text FROM messages m WHERE m.seq = ?2"),
                params![OWNER_SESSION, seq],
                |row| Ok((summary(row)?, row.get("text")?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let deliveries = snapshot
            .prepare(&format!(
                "SELECT {DELIVERY_COLUMNS}, recipient_node FROM deliveries WHERE seq = ?1
             ORDER BY recipient_name, recipient_session"
            ))?
            .query_map([seq], |row| {
                Ok(TraceDelivery {
                    delivery: delivery_record(row)?,
                    recipient_node: row.get("recipient_node")?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let thread = if message.topic.is_some() {
            let root = message.root_seq.unwrap_or(seq);
            let mut statement = snapshot.prepare(&format!(
                "SELECT {SUMMARY} FROM messages m WHERE m.seq = ?2 OR m.root_seq = ?2 ORDER BY m.seq"
            ))?;
            statement
                .query_map(params![OWNER_SESSION, root], summary)?
                .collect::<Result<_, _>>()?
        } else {
            Vec::new()
        };
        let work = snapshot.prepare(
            "SELECT w.name, g.name, w.state FROM group_work w JOIN work_groups g ON g.id = w.group_id
             WHERE w.seq = ?1 ORDER BY g.name",
        )?.query_map([seq], |row| {
            Ok(TraceWork { name: row.get(0)?, group: row.get(1)?, state: row.get(2)? })
        })?.collect::<Result<_, _>>()?;
        snapshot.commit()?;
        Ok(Some(Trace {
            message,
            text,
            deliveries,
            thread,
            work,
        }))
    }

    /// Only the specified inbound reply, shared across owner devices. Returns
    /// false for an already read, expired or non-mailbox message.
    pub fn mark_read(&self, seq: i64) -> Result<bool, MessageLogError> {
        Ok(self.database.connection().execute(
            &format!(
                "INSERT INTO owner_message_reads (seq) {INCOMING} AND d.seq = ?2
                      ON CONFLICT(seq) DO NOTHING"
            ),
            params![OWNER_SESSION, seq],
        )? != 0)
    }

    pub fn unread_count(&self) -> Result<u64, MessageLogError> {
        Ok(self.database.connection().query_row(
            &format!(
                "SELECT COUNT(*) FROM ({INCOMING}) inbox
                      WHERE NOT EXISTS (SELECT 1 FROM owner_message_reads WHERE seq = inbox.seq)"
            ),
            [OWNER_SESSION],
            |row| row_u64(row, 0),
        )?)
    }
}

fn summary(row: &Row<'_>) -> rusqlite::Result<Activity> {
    let statuses: String = row.get(13)?;
    let statuses = serde_json::from_str(&statuses).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(13, Type::Text, Box::new(error))
    })?;
    Ok(Activity {
        seq: row.get(0)?,
        created_ms: row_u64(row, 1)?,
        kind: row.get(2)?,
        topic: row.get(3)?,
        sender: row.get(4)?,
        sender_session: row.get(5)?,
        sender_handle: row.get(6)?,
        node: row.get(7)?,
        node_label: row.get(8)?,
        root_seq: row.get(9)?,
        parent_seq: row.get(10)?,
        replies: row_u64(row, 11)?,
        skipped: row_u64(row, 12)?,
        statuses,
        unread: row.get(14)?,
    })
}
