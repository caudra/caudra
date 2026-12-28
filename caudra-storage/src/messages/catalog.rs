//! Managed topic settings outlive all messages and subscriptions.

use super::{MessageLog, MessageLogError, row_u64, sql_ms};
use crate::spaces::{self, split_scoped};
use crate::topics::parse_topic;
use rusqlite::{Connection, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

pub const MAX_TOPIC_DESCRIPTION_BYTES: usize = 1024;

/// Schema 84. Reads belong to retained messages, not to the unrelated
/// topic catch-up cursors. Deleting a message already bumps the revision.
pub(crate) const CONTROL_SCHEMA: &str = "
ALTER TABLE deliveries ADD COLUMN recipient_node TEXT;
CREATE INDEX deliveries_node ON deliveries(recipient_node, seq) WHERE recipient_node IS NOT NULL;
CREATE TABLE message_topics (
    name TEXT PRIMARY KEY,
    description TEXT NOT NULL,
    archived INTEGER NOT NULL CHECK (archived IN (0, 1)),
    revision INTEGER NOT NULL CHECK (revision > 0),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE owner_message_reads (
    seq INTEGER PRIMARY KEY REFERENCES messages(seq) ON DELETE CASCADE
) STRICT;
CREATE TRIGGER message_topics_insert_revision AFTER INSERT ON message_topics BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER message_topics_update_revision AFTER UPDATE ON message_topics BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER owner_message_reads_revision AFTER INSERT ON owner_message_reads BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE INDEX messages_sender ON messages(sender_session, seq);
CREATE INDEX messages_node ON messages(sender_node, seq) WHERE sender_node IS NOT NULL;
CREATE INDEX deliveries_recipient ON deliveries(recipient_session, seq);
CREATE INDEX deliveries_status ON deliveries(status, seq);
CREATE INDEX group_work_state ON group_work(state, seq);
CREATE INDEX work_attempts_owner ON work_attempts(owner_session, work_id);
";

const TOPIC_COLUMNS: &str = "n.name, COALESCE(t.description, ''), COALESCE(t.archived, 0),
    COALESCE(t.revision, 0), COUNT(m.seq), MAX(m.created_ms)";
const TOPIC_JOINS: &str = "LEFT JOIN message_topics t ON t.name = n.name
    LEFT JOIN messages m ON m.topic = n.name GROUP BY n.name";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicEntry {
    pub name: String,
    pub description: String,
    pub archived: bool,
    /// Zero for a topic observed only in retained history.
    pub revision: u64,
    pub count: u64,
    pub latest_ms: Option<u64>,
}

impl MessageLog {
    /// Exact names from the catalog and retained history, including replies.
    /// The hub can add names known only through its current subscriptions.
    pub fn topics(&self) -> Result<Vec<TopicEntry>, MessageLogError> {
        let mut statement = self.database.connection().prepare(&format!(
            "WITH names(name) AS (SELECT name FROM message_topics
                 UNION SELECT topic FROM messages WHERE topic IS NOT NULL)
             SELECT {TOPIC_COLUMNS} FROM names n {TOPIC_JOINS} ORDER BY n.name"
        ))?;
        let rows = statement.query_map([], entry)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn topic_archived(&self, name: &str) -> Result<bool, MessageLogError> {
        archived(self.database.connection(), name)
    }

    /// Revision zero creates or adopts an exact topic of a space that exists,
    /// except one whose name means a topic shared with that space. A later
    /// write must name the version it replaces, including on archive and
    /// restore.
    pub fn save_topic(
        &mut self,
        name: &str,
        description: &str,
        archived: bool,
        revision: u64,
        now_ms: u64,
    ) -> Result<TopicEntry, MessageLogError> {
        let (space, plain) = split_scoped(name);
        parse_topic(plain).map_err(|_| MessageLogError::Invalid("topic"))?;
        if description.len() > MAX_TOPIC_DESCRIPTION_BYTES || description.contains('\0') {
            return Err(MessageLogError::Invalid("description"));
        }
        let now = sql_ms(now_ms)?;
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = if revision == 0 {
            spaces::check_holder(&transaction, space)?;
            if spaces::tree(&transaction)?.topic(space, plain) != name {
                return Err(MessageLogError::TopicConflict);
            }
            transaction.execute(
                "INSERT INTO message_topics (name, description, archived, revision, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, 1, ?4, ?4) ON CONFLICT(name) DO NOTHING",
                params![name, description, archived, now],
            )?
        } else {
            let revision = i64::try_from(revision).map_err(|_| MessageLogError::TopicConflict)?;
            transaction.execute(
                "UPDATE message_topics SET description = ?2, archived = ?3,
                     revision = revision + 1, updated_ms = ?4 WHERE name = ?1 AND revision = ?5",
                params![name, description, archived, now, revision],
            )?
        };
        if changed == 0 {
            return Err(MessageLogError::TopicConflict);
        }
        let saved = transaction.query_row(
            &format!("SELECT {TOPIC_COLUMNS} FROM (SELECT ?1 AS name) n {TOPIC_JOINS}"),
            [name],
            entry,
        )?;
        transaction.commit()?;
        Ok(saved)
    }
}

pub(super) fn archived(connection: &Connection, name: &str) -> Result<bool, MessageLogError> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM message_topics WHERE name = ?1 AND archived = 1)",
        [name],
        |row| row.get(0),
    )?)
}

fn entry(row: &Row<'_>) -> rusqlite::Result<TopicEntry> {
    Ok(TopicEntry {
        name: row.get(0)?,
        description: row.get(1)?,
        archived: row.get(2)?,
        revision: row_u64(row, 3)?,
        count: row_u64(row, 4)?,
        latest_ms: row
            .get::<_, Option<i64>>(5)?
            .map(|_| row_u64(row, 5))
            .transpose()?,
    })
}
