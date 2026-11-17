//! Hub alias pins and queued mail in the shared session database.

use rusqlite::{OptionalExtension, Row, params};

use crate::StateDir;
use crate::id::AgentId;
use crate::sessions::{SessionDatabase, SessionError, from_i64, from_i64_usize, to_i64};

pub(crate) const TABLES: &str = r#"
CREATE TABLE mail_agents (
    agent_id    TEXT PRIMARY KEY,
    alias       TEXT NOT NULL UNIQUE,
    node        TEXT NOT NULL,
    origin_hub  TEXT NOT NULL,
    generated   INTEGER NOT NULL,
    created_ms  INTEGER NOT NULL,
    seen_ms     INTEGER NOT NULL
);
CREATE TABLE mail_queue (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id     TEXT NOT NULL REFERENCES mail_agents(agent_id),
    sender_route TEXT NOT NULL,
    message_id   TEXT NOT NULL,
    delivery     TEXT NOT NULL,
    created_ms   INTEGER NOT NULL,
    expires_ms   INTEGER NOT NULL,
    attempts     INTEGER NOT NULL DEFAULT 0,
    UNIQUE(sender_route, message_id)
);
CREATE INDEX mail_queue_agent_id ON mail_queue(agent_id, id);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPin {
    pub agent: AgentId,
    pub alias: String,
    pub node: String,
    pub origin_hub: String,
    pub generated: bool,
    pub created_ms: u64,
    pub seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMail {
    pub agent: AgentId,
    pub sender_route: String,
    pub message_id: String,
    pub delivery: String,
    pub created_ms: u64,
    pub expires_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedMail {
    pub id: i64,
    pub mail: NewMail,
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailCounts {
    pub agent: usize,
    pub total: usize,
}

/// Synchronous operations; callers must keep database work off async executors.
pub struct MailQueue {
    database: SessionDatabase,
}

impl MailQueue {
    pub fn open(state: &StateDir) -> Result<Self, SessionError> {
        Ok(Self {
            database: SessionDatabase::open_state(state)?,
        })
    }

    pub fn pin(&self, alias: &str) -> Result<Option<AgentPin>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(
            "SELECT agent_id, alias, node, origin_hub, generated, created_ms, seen_ms
             FROM mail_agents WHERE alias = ?1",
        )?;
        let mut rows = statement.query([alias])?;
        rows.next()?
            .map(|row| {
                Ok(AgentPin {
                    agent: agent_id(row, 0)?,
                    alias: row.get(1)?,
                    node: row.get(2)?,
                    origin_hub: row.get(3)?,
                    generated: row.get(4)?,
                    created_ms: from_i64(row.get(5)?, "mail created_ms")?,
                    seen_ms: from_i64(row.get(6)?, "mail seen_ms")?,
                })
            })
            .transpose()
    }

    pub fn insert_pin(&self, pin: &AgentPin) -> Result<(), SessionError> {
        self.database.connection().execute(
            "INSERT INTO mail_agents
             (agent_id, alias, node, origin_hub, generated, created_ms, seen_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(alias) DO NOTHING",
            params![
                pin.agent.to_string(),
                pin.alias,
                pin.node,
                pin.origin_hub,
                pin.generated,
                to_i64(pin.created_ms, "mail created_ms")?,
                to_i64(pin.seen_ms, "mail seen_ms")?,
            ],
        )?;
        Ok(())
    }

    pub fn touch(&self, agent: &AgentId, seen_ms: u64) -> Result<(), SessionError> {
        self.database.connection().execute(
            "UPDATE mail_agents SET seen_ms = ?2 WHERE agent_id = ?1",
            params![agent.to_string(), to_i64(seen_ms, "mail seen_ms")?],
        )?;
        Ok(())
    }

    pub fn prune(&self, seen_before_ms: u64) -> Result<usize, SessionError> {
        Ok(self.database.connection().execute(
            "DELETE FROM mail_agents WHERE generated = 1 AND seen_ms < ?1
             AND NOT EXISTS (SELECT 1 FROM mail_queue WHERE agent_id = mail_agents.agent_id)",
            [to_i64(seen_before_ms, "mail seen_ms")?],
        )?)
    }

    pub fn queued_id(
        &self,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<i64>, SessionError> {
        Ok(self
            .database
            .connection()
            .query_row(
                "SELECT id FROM mail_queue WHERE sender_route = ?1 AND message_id = ?2",
                params![sender_route, message_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn enqueue(&self, mail: &NewMail) -> Result<i64, SessionError> {
        Ok(self.database.connection().query_row(
            "INSERT INTO mail_queue
             (agent_id, sender_route, message_id, delivery, created_ms, expires_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(sender_route, message_id) DO UPDATE SET message_id = mail_queue.message_id
             RETURNING id",
            params![
                mail.agent.to_string(),
                mail.sender_route,
                mail.message_id,
                mail.delivery,
                to_i64(mail.created_ms, "mail created_ms")?,
                to_i64(mail.expires_ms, "mail expires_ms")?,
            ],
            |row| row.get(0),
        )?)
    }

    pub fn queued(&self, agent: &AgentId) -> Result<Vec<QueuedMail>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(
            "SELECT id, agent_id, sender_route, message_id, delivery, created_ms, expires_ms, attempts
             FROM mail_queue WHERE agent_id = ?1 ORDER BY id",
        )?;
        let mut rows = statement.query([agent.to_string()])?;
        let mut queue = Vec::new();
        while let Some(row) = rows.next()? {
            queue.push(QueuedMail {
                id: row.get(0)?,
                mail: NewMail {
                    agent: agent_id(row, 1)?,
                    sender_route: row.get(2)?,
                    message_id: row.get(3)?,
                    delivery: row.get(4)?,
                    created_ms: from_i64(row.get(5)?, "mail created_ms")?,
                    expires_ms: from_i64(row.get(6)?, "mail expires_ms")?,
                },
                attempts: row.get(7)?,
            });
        }
        Ok(queue)
    }

    pub fn attempted(&self, id: i64) -> Result<(), SessionError> {
        self.database.connection().execute(
            "UPDATE mail_queue SET attempts = attempts + 1 WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<(), SessionError> {
        self.database
            .connection()
            .execute("DELETE FROM mail_queue WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn expire(&self, now_ms: u64) -> Result<usize, SessionError> {
        Ok(self.database.connection().execute(
            "DELETE FROM mail_queue WHERE expires_ms <= ?1",
            [to_i64(now_ms, "mail expires_ms")?],
        )?)
    }

    pub fn counts(&self, agent: &AgentId) -> Result<MailCounts, SessionError> {
        let (agent, total): (i64, i64) = self.database.connection().query_row(
            "SELECT (SELECT count(*) FROM mail_queue WHERE agent_id = ?1),
                    (SELECT count(*) FROM mail_queue)",
            [agent.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(MailCounts {
            agent: from_i64_usize(agent, "mail agent count")?,
            total: from_i64_usize(total, "mail total count")?,
        })
    }
}

fn agent_id(row: &Row<'_>, column: usize) -> Result<AgentId, SessionError> {
    let value: String = row.get(column)?;
    value
        .parse()
        .map_err(|error| SessionError::CorruptDatabaseValue {
            field: "mail agent_id",
            reason: format!("{error}"),
        })
}
