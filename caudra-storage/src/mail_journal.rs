//! The receiving process's delivery journal: which hub deliveries an agent
//! already took, under which envelope digest, and what it answered. It lives
//! beside the conversation in the receiver's own database and is written in
//! the same transaction as the session save that admits the message, so a
//! redelivery after a crash is recognised exactly when the observation it
//! produced was committed. Nothing ties it to a session, so rewinding the
//! conversation keeps it.
//!
//! It also keeps the turn spend this node owes its hub until the hub
//! answers the report, so a restart reports it again.

use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::StateDir;
use crate::agents::{ConversationBinding, conversation_row, revisions};
use crate::chains::REPORT_RETENTION_MS;
use crate::columns::{UnknownVariant, text_enum};
use crate::id::{AgentId, IdParseError, SessionId, SpaceId};
use crate::sessions::{SessionDatabase, SessionError, from_i64, to_i64};
use crate::spaces::limits::Limits;
use crate::spaces::{HUB_ACTOR, limit_agent};

/// Schema 58.
pub(crate) const TABLE: &str = r#"
CREATE TABLE mail_journal (
    id           INTEGER PRIMARY KEY,
    identity     TEXT NOT NULL,
    sender_route TEXT NOT NULL,
    message_id   TEXT NOT NULL,
    digest       BLOB NOT NULL CHECK (length(digest) = 32),
    status       TEXT NOT NULL CHECK (status IN ('delivered', 'held', 'queued', 'refused')),
    recorded_ms  INTEGER NOT NULL,
    updated_ms   INTEGER NOT NULL,
    UNIQUE (identity, sender_route, message_id)
) STRICT;
CREATE INDEX mail_journal_identity ON mail_journal(identity, id);
CREATE INDEX mail_journal_recorded ON mail_journal(recorded_ms);
CREATE TABLE mail_held (
    id           INTEGER PRIMARY KEY,
    identity     TEXT NOT NULL,
    sender_route TEXT NOT NULL,
    message_id   TEXT NOT NULL,
    digest       BLOB NOT NULL CHECK (length(digest) = 32),
    envelope     TEXT NOT NULL,
    held_ms      INTEGER NOT NULL,
    verdict      TEXT,
    UNIQUE (identity, sender_route, message_id)
) STRICT;
CREATE INDEX mail_held_identity ON mail_held(identity, id);
CREATE TABLE mail_owed (
    identity TEXT NOT NULL,
    queue_row INTEGER NOT NULL,
    nonce    TEXT NOT NULL,
    outcome  TEXT NOT NULL,
    owed_ms  INTEGER NOT NULL,
    PRIMARY KEY (identity, queue_row)
) STRICT, WITHOUT ROWID;
CREATE INDEX mail_owed_time ON mail_owed(owed_ms);
CREATE TABLE spend_owed (
    turn_key TEXT PRIMARY KEY,
    node     TEXT,
    spend    TEXT NOT NULL,
    owed_ms  INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX spend_owed_time ON spend_owed(owed_ms);
CREATE TABLE agent_sessions (
    agent_id   TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK (generation >= 1),
    bound_ms   INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
"#;

pub const DIGEST_BYTES: usize = 32;
/// The hub retries queued mail for seven days; a day more covers clock skew
/// between the hub and this machine.
pub const JOURNAL_RETENTION_MS: u64 = 8 * 24 * 60 * 60 * 1000;
/// Ten times the hub's per-agent queue cap.
pub const MAX_JOURNAL_PER_IDENTITY: usize = 10_000;
/// The hub's per-agent queue cap.
pub const MAX_HELD_PER_IDENTITY: usize = 1_000;
/// Spend reports kept for the hub. Past it the oldest goes uncharged.
pub const MAX_OWED_SPENDS: usize = 10_000;

const TIME_FIELD: &str = "mail_journal time";
const COUNT_FIELD: &str = "mail_journal count";
const GENERATION_FIELD: &str = "agent_sessions.generation";
const IDENTITY_FIELD: &str = "mail_held.identity";
const DIGEST_FIELD: &str = "mail_journal.digest";
const STATUS_FIELD: &str = "mail_journal.status";

text_enum! {
    JournalStatus as "mail journal status" {
        Delivered = "delivered",
        Held = "held",
        Queued = "queued",
        Refused = "refused",
    }
}

pub type EnvelopeDigest = [u8; DIGEST_BYTES];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// The agent that received the message.
    pub identity: AgentId,
    pub sender_route: String,
    pub message_id: String,
    /// The SHA-256 of the immutable envelope.
    pub digest: EnvelopeDigest,
    pub status: JournalStatus,
    pub now_ms: u64,
    /// What the hub is owed for the message once this commits.
    pub owed: Option<OwedSettlement>,
}

/// A settlement the hub has not acknowledged, kept so a restarted receiver
/// sends it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedSettlement {
    /// The hub's queue row.
    pub row: i64,
    pub nonce: String,
    /// The answer, opaque here.
    pub outcome: String,
}

/// A persistent agent as its hub wakes it.
#[derive(Debug)]
pub struct WokenAgent<'a> {
    pub id: &'a AgentId,
    pub generation: u64,
    /// What a refusal calls the agent.
    pub name: &'a str,
    pub space: SpaceId,
    pub limits: &'a Limits,
}

/// A turn's spend the hub has not answered, kept so a restarted node reports
/// it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedSpend {
    /// Names the turn; the hub charges each once.
    pub turn_key: String,
    /// The node the spend was reported as, or none while it was unlinked.
    pub node: Option<String>,
    /// The report, opaque here.
    pub spend: String,
    pub owed_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalRecord {
    pub digest: EnvelopeDigest,
    pub status: JournalStatus,
    pub recorded_ms: u64,
    pub updated_ms: u64,
}

/// A message the receiver holds for review, kept until a decision journals
/// what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldEnvelope {
    pub identity: AgentId,
    pub sender_route: String,
    pub message_id: String,
    pub digest: EnvelopeDigest,
    /// What the receiver admits the message from again; opaque here.
    pub envelope: String,
    pub held_ms: u64,
    /// What content screening found in it, once it finished; opaque here.
    pub verdict: Option<String>,
}

/// What opening an agent's conversation on this node answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionBind {
    /// Bound now, or already bound to the same session and generation.
    Bound(ConversationBinding),
    /// A newer generation, or another session under the same one, holds it.
    Fenced(ConversationBinding),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalWrite {
    /// Recorded new, or the status of the same envelope updated.
    Recorded,
    /// The message id was journaled under another envelope, which stays.
    DigestMismatch,
}

/// Journals `entry` inside the caller's transaction, so it commits or rolls
/// back with the rest of it. Drops this identity's oldest records past
/// [`MAX_JOURNAL_PER_IDENTITY`] and every record past retention.
pub fn record(
    transaction: &Transaction<'_>,
    entry: &JournalEntry,
) -> Result<JournalWrite, SessionError> {
    let identity = entry.identity.to_string();
    let now = to_i64(entry.now_ms, TIME_FIELD)?;
    let written = transaction.execute(
        "INSERT INTO mail_journal
         (identity, sender_route, message_id, digest, status, recorded_ms, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
         ON CONFLICT (identity, sender_route, message_id) DO UPDATE
             SET status = excluded.status, updated_ms = excluded.updated_ms
             WHERE digest = excluded.digest",
        params![
            identity,
            entry.sender_route,
            entry.message_id,
            entry.digest.as_slice(),
            entry.status.as_str(),
            now,
        ],
    )?;
    transaction.execute(
        "DELETE FROM mail_journal WHERE identity = ?1 AND id <= (
             SELECT id FROM mail_journal WHERE identity = ?1
             ORDER BY id DESC LIMIT 1 OFFSET ?2)",
        params![identity, to_i64(MAX_JOURNAL_PER_IDENTITY, COUNT_FIELD)?],
    )?;
    transaction.execute(
        "DELETE FROM mail_journal WHERE recorded_ms <= ?1",
        [to_i64(
            entry.now_ms.saturating_sub(JOURNAL_RETENTION_MS),
            TIME_FIELD,
        )?],
    )?;
    transaction.execute(
        "DELETE FROM mail_owed WHERE owed_ms <= ?1",
        [to_i64(
            entry.now_ms.saturating_sub(JOURNAL_RETENTION_MS),
            TIME_FIELD,
        )?],
    )?;
    if written == 0 {
        return Ok(JournalWrite::DigestMismatch);
    }
    if let Some(owed) = &entry.owed {
        transaction.execute(
            "INSERT INTO mail_owed (identity, queue_row, nonce, outcome, owed_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (identity, queue_row) DO UPDATE SET nonce = excluded.nonce,
                 outcome = excluded.outcome, owed_ms = excluded.owed_ms",
            params![identity, owed.row, owed.nonce, owed.outcome, now],
        )?;
    }
    if entry.status != JournalStatus::Held {
        transaction.execute(
            "DELETE FROM mail_held
             WHERE identity = ?1 AND sender_route = ?2 AND message_id = ?3",
            params![identity, entry.sender_route, entry.message_id],
        )?;
    }
    Ok(JournalWrite::Recorded)
}

fn held_row(row: &Row<'_>) -> Result<HeldEnvelope, SessionError> {
    let identity: String = row.get(0)?;
    let digest: Vec<u8> = row.get(3)?;
    Ok(HeldEnvelope {
        identity: identity.parse().map_err(|error: IdParseError| {
            SessionError::CorruptDatabaseValue {
                field: IDENTITY_FIELD,
                reason: error.to_string(),
            }
        })?,
        sender_route: row.get(1)?,
        message_id: row.get(2)?,
        digest: digest.try_into().map_err(|digest: Vec<u8>| {
            SessionError::CorruptDatabaseValue {
                field: DIGEST_FIELD,
                reason: format!("{} bytes", digest.len()),
            }
        })?,
        envelope: row.get(4)?,
        held_ms: from_i64(row.get(5)?, TIME_FIELD)?,
        verdict: row.get(6)?,
    })
}

pub fn lookup(
    connection: &Connection,
    identity: &AgentId,
    sender_route: &str,
    message_id: &str,
) -> Result<Option<JournalRecord>, SessionError> {
    let stored = connection
        .query_row(
            "SELECT digest, status, recorded_ms, updated_ms FROM mail_journal
             WHERE identity = ?1 AND sender_route = ?2 AND message_id = ?3",
            params![identity.to_string(), sender_route, message_id],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    stored
        .map(|(digest, status, recorded_ms, updated_ms)| {
            Ok(JournalRecord {
                digest: digest.try_into().map_err(|digest: Vec<u8>| {
                    SessionError::CorruptDatabaseValue {
                        field: DIGEST_FIELD,
                        reason: format!("{} bytes", digest.len()),
                    }
                })?,
                status: status.parse().map_err(|error: UnknownVariant| {
                    SessionError::CorruptDatabaseValue {
                        field: STATUS_FIELD,
                        reason: error.to_string(),
                    }
                })?,
                recorded_ms: from_i64(recorded_ms, TIME_FIELD)?,
                updated_ms: from_i64(updated_ms, TIME_FIELD)?,
            })
        })
        .transpose()
}

/// The journal outside a session save, for lookups before admission.
/// Synchronous operations; callers must keep database work off async executors.
pub struct MailJournal {
    database: SessionDatabase,
}

impl MailJournal {
    pub fn open(state: &StateDir) -> Result<Self, SessionError> {
        Ok(Self {
            database: SessionDatabase::open_state(state)?,
        })
    }

    pub fn lookup(
        &self,
        identity: &AgentId,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<JournalRecord>, SessionError> {
        lookup(
            self.database.connection(),
            identity,
            sender_route,
            message_id,
        )
    }

    /// Journals an answer that commits no observation, such as a refusal.
    pub fn record(&mut self, entry: &JournalEntry) -> Result<JournalWrite, SessionError> {
        let transaction = self.immediate()?;
        let written = record(&transaction, entry)?;
        transaction.commit()?;
        Ok(written)
    }

    /// Keeps `held` until a journaled answer for it drops it. Another
    /// envelope under a held message id leaves the first. Drops this
    /// identity's oldest past [`MAX_HELD_PER_IDENTITY`] and every one past
    /// retention.
    pub fn hold(&mut self, held: &HeldEnvelope) -> Result<(), SessionError> {
        let identity = held.identity.to_string();
        let transaction = self.immediate()?;
        transaction.execute(
            "INSERT INTO mail_held
             (identity, sender_route, message_id, digest, envelope, held_ms, verdict)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7 WHERE NOT EXISTS (
                 SELECT 1 FROM mail_journal
                 WHERE identity = ?1 AND sender_route = ?2 AND message_id = ?3
                     AND status != 'held')
             ON CONFLICT (identity, sender_route, message_id) DO NOTHING",
            params![
                identity,
                held.sender_route,
                held.message_id,
                held.digest.as_slice(),
                held.envelope,
                to_i64(held.held_ms, TIME_FIELD)?,
                held.verdict,
            ],
        )?;
        transaction.execute(
            "DELETE FROM mail_held WHERE identity = ?1 AND id <= (
                 SELECT id FROM mail_held WHERE identity = ?1
                 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
            params![identity, to_i64(MAX_HELD_PER_IDENTITY, COUNT_FIELD)?],
        )?;
        transaction.execute(
            "DELETE FROM mail_held WHERE held_ms <= ?1",
            [to_i64(
                held.held_ms.saturating_sub(JOURNAL_RETENTION_MS),
                TIME_FIELD,
            )?],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Records what content screening found in the message `identity` keeps
    /// from `sender_route` as `message_id`, so a restart never screens it
    /// again. False when nothing keeps it.
    pub fn screened(
        &mut self,
        identity: &AgentId,
        sender_route: &str,
        message_id: &str,
        verdict: &str,
    ) -> Result<bool, SessionError> {
        Ok(self.database.connection().execute(
            "UPDATE mail_held SET verdict = ?4
             WHERE identity = ?1 AND sender_route = ?2 AND message_id = ?3",
            params![identity.to_string(), sender_route, message_id, verdict],
        )? > 0)
    }

    /// What `identity` owes the hub and the hub has not acknowledged, oldest
    /// first.
    pub fn owed(&self, identity: &AgentId) -> Result<Vec<OwedSettlement>, SessionError> {
        let mut statement = self.database.connection().prepare(
            "SELECT queue_row, nonce, outcome FROM mail_owed
             WHERE identity = ?1 ORDER BY owed_ms, queue_row",
        )?;
        let rows = statement.query_map([identity.to_string()], |row| {
            Ok(OwedSettlement {
                row: row.get(0)?,
                nonce: row.get(1)?,
                outcome: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forgets what `identity` owed for the hub's queue `row` once the hub
    /// acknowledged it.
    pub fn acknowledged(&mut self, identity: &AgentId, row: i64) -> Result<(), SessionError> {
        self.database.connection().execute(
            "DELETE FROM mail_owed WHERE identity = ?1 AND queue_row = ?2",
            params![identity.to_string(), row],
        )?;
        Ok(())
    }

    /// Keeps `owed` until the hub answers it; a turn key kept already stays
    /// as it was. Drops the oldest past [`MAX_OWED_SPENDS`] and every one the
    /// hub no longer recognises as charged, answering how many it dropped.
    pub fn owe_spend(&mut self, owed: &OwedSpend) -> Result<usize, SessionError> {
        let transaction = self.immediate()?;
        transaction.execute(
            "INSERT INTO spend_owed (turn_key, node, spend, owed_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (turn_key) DO NOTHING",
            params![
                owed.turn_key,
                owed.node,
                owed.spend,
                to_i64(owed.owed_ms, TIME_FIELD)?
            ],
        )?;
        let dropped = transaction.execute(
            "DELETE FROM spend_owed WHERE owed_ms <= ?1 OR turn_key IN (
                 SELECT turn_key FROM spend_owed
                 ORDER BY owed_ms DESC, turn_key DESC LIMIT -1 OFFSET ?2)",
            params![
                to_i64(owed.owed_ms.saturating_sub(REPORT_RETENTION_MS), TIME_FIELD)?,
                to_i64(MAX_OWED_SPENDS, COUNT_FIELD)?
            ],
        )?;
        transaction.commit()?;
        Ok(dropped)
    }

    /// The spend owed as `node`, or while unlinked, that the hub still
    /// recognises at `now_ms`, oldest first.
    pub fn owed_spends(&self, node: &str, now_ms: u64) -> Result<Vec<OwedSpend>, SessionError> {
        let mut statement = self.database.connection().prepare(
            "SELECT turn_key, node, spend, owed_ms FROM spend_owed
             WHERE (node = ?1 OR node IS NULL) AND owed_ms > ?2
             ORDER BY owed_ms, turn_key",
        )?;
        let since = to_i64(now_ms.saturating_sub(REPORT_RETENTION_MS), TIME_FIELD)?;
        let rows = statement.query_map(params![node, since], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, i64>(3)?))
        })?;
        rows.map(|row| {
            let (turn_key, node, spend, owed_ms) = row?;
            Ok(OwedSpend {
                turn_key,
                node,
                spend,
                owed_ms: from_i64(owed_ms, TIME_FIELD)?,
            })
        })
        .collect()
    }

    /// Forgets the spend of `turn_key` once the hub answered its report.
    pub fn spend_answered(&mut self, turn_key: &str) -> Result<(), SessionError> {
        self.database
            .connection()
            .execute("DELETE FROM spend_owed WHERE turn_key = ?1", [turn_key])?;
        Ok(())
    }

    /// What `identity` holds for review, oldest first.
    pub fn held(&self, identity: &AgentId) -> Result<Vec<HeldEnvelope>, SessionError> {
        let mut statement = self.database.connection().prepare(
            "SELECT identity, sender_route, message_id, digest, envelope, held_ms, verdict
             FROM mail_held WHERE identity = ?1 ORDER BY id",
        )?;
        let rows = statement.query_map([identity.to_string()], |row| Ok(held_row(row)))?;
        rows.map(|row| row?).collect()
    }

    /// Binds `agent` to `session` under its generation on this node, unless a
    /// newer generation, or another session under the same one, holds it, and
    /// holds that conversation to its limits from now on. If this node has the
    /// agent's definition, those are the limits it sets now, as the wake can be
    /// older. Binding the same session under the same generation again changes
    /// nothing, so a retried open answers as the first did.
    pub fn bind_session(
        &mut self,
        agent: &WokenAgent<'_>,
        session: &SessionId,
        now_ms: u64,
    ) -> Result<SessionBind, SessionError> {
        let generation = agent.generation;
        let transaction = self.immediate()?;
        match agent_session_on(&transaction, agent.id)? {
            Some(current) if current.generation == generation && current.session == *session => {
                return Ok(SessionBind::Bound(current));
            }
            Some(current) if current.generation >= generation => {
                return Ok(SessionBind::Fenced(current));
            }
            _ => {}
        }
        transaction.execute(
            "INSERT INTO agent_sessions (agent_id, session_id, generation, bound_ms, name)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (agent_id) DO UPDATE SET session_id = excluded.session_id,
                 generation = excluded.generation, bound_ms = excluded.bound_ms,
                 name = excluded.name",
            params![
                agent.id.to_string(),
                session.to_string(),
                to_i64(generation, GENERATION_FIELD)?,
                to_i64(now_ms, TIME_FIELD)?,
                agent.name,
            ],
        )?;
        let newest = revisions(&transaction, agent.id, 1)?.pop();
        let limits = newest
            .as_ref()
            .map_or(agent.limits, |newest| &newest.definition.limits);
        limit_agent(&transaction, agent.id, limits, agent.space, HUB_ACTOR)?;
        transaction.commit()?;
        Ok(SessionBind::Bound(ConversationBinding {
            agent: *agent.id,
            session: *session,
            generation,
            bound_ms: now_ms,
        }))
    }

    pub fn agent_session(
        &self,
        agent: &AgentId,
    ) -> Result<Option<ConversationBinding>, SessionError> {
        agent_session_on(self.database.connection(), agent)
    }

    fn immediate(&mut self) -> Result<Transaction<'_>, SessionError> {
        Ok(self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

fn agent_session_on(
    connection: &Connection,
    agent: &AgentId,
) -> Result<Option<ConversationBinding>, SessionError> {
    connection
        .query_row(
            "SELECT agent_id, session_id, generation, bound_ms FROM agent_sessions
             WHERE agent_id = ?1",
            [agent.to_string()],
            |row| Ok(conversation_row(row)),
        )
        .optional()?
        .transpose()
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        DIGEST_BYTES, HeldEnvelope, JOURNAL_RETENTION_MS, JournalEntry, JournalStatus,
        JournalWrite, MAX_JOURNAL_PER_IDENTITY, MAX_OWED_SPENDS, MailJournal, OwedSettlement,
        OwedSpend, REPORT_RETENTION_MS, SessionBind, WokenAgent, lookup, record,
    };
    use crate::StateDir;
    use crate::id::{AgentId, SessionId};
    use crate::sessions::SessionDatabase;
    use crate::spaces::limits::Limits;
    use crate::spaces::{GENERAL, rewrite_limits};

    const ROUTE: &str = "sender-route";
    const MESSAGE: &str = "message";
    const ENVELOPE: &str = "{}";
    const VERDICT: &str = "{\"verdict\":\"clean\"}";
    const DIGEST: [u8; DIGEST_BYTES] = [1; DIGEST_BYTES];
    const OTHER_DIGEST: [u8; DIGEST_BYTES] = [2; DIGEST_BYTES];
    const NOW: u64 = 1_800_000_000_000;
    const QUEUE_ROW: i64 = 7;
    const NONCE: &str = "nonce";
    const OUTCOME: &str = "settled";
    const SPEND: &str = "{\"micros\":1}";
    const NODE: &str = "node";
    const OTHER_NODE: &str = "other-node";
    const TURN_KEY: &str = "session/turn";
    const UNLINKED_TURN_KEY: &str = "session/unlinked-turn";
    const OTHER_TURN_KEY: &str = "session/other-turn";
    const NAME: &str = "release";
    const ACTOR: &str = "test";

    fn fixture() -> (TempDir, StateDir) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        (temp, state)
    }

    fn woken<'a>(id: &'a AgentId, generation: u64, limits: &'a Limits) -> WokenAgent<'a> {
        WokenAgent {
            id,
            generation,
            name: NAME,
            space: GENERAL,
            limits,
        }
    }

    fn entry(
        identity: AgentId,
        message: &str,
        digest: [u8; DIGEST_BYTES],
        now_ms: u64,
    ) -> JournalEntry {
        JournalEntry {
            identity,
            sender_route: ROUTE.into(),
            message_id: message.into(),
            digest,
            status: JournalStatus::Held,
            now_ms,
            owed: None,
        }
    }

    #[test_case(false; "rolled_back")]
    #[test_case(true; "committed")]
    fn a_record_lives_and_dies_with_the_callers_transaction(commit: bool) {
        let (_temp, state) = fixture();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let identity = AgentId::generate();
        let transaction = database.connection_mut().transaction().unwrap();
        assert_eq!(
            record(&transaction, &entry(identity, MESSAGE, DIGEST, NOW)).unwrap(),
            JournalWrite::Recorded
        );
        if commit {
            transaction.commit().unwrap();
        } else {
            transaction.rollback().unwrap();
        }
        let stored = lookup(database.connection(), &identity, ROUTE, MESSAGE).unwrap();
        assert_eq!(stored.map(|record| record.digest), commit.then_some(DIGEST));
    }

    #[test]
    fn another_envelope_under_a_journaled_id_keeps_the_first() {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        let identity = AgentId::generate();
        journal
            .record(&entry(identity, MESSAGE, DIGEST, NOW))
            .unwrap();
        assert_eq!(
            journal
                .record(&entry(identity, MESSAGE, OTHER_DIGEST, NOW))
                .unwrap(),
            JournalWrite::DigestMismatch
        );
        let delivered = JournalEntry {
            status: JournalStatus::Delivered,
            ..entry(identity, MESSAGE, DIGEST, NOW + 1)
        };
        assert_eq!(journal.record(&delivered).unwrap(), JournalWrite::Recorded);
        let stored = journal.lookup(&identity, ROUTE, MESSAGE).unwrap().unwrap();
        assert_eq!(
            (
                stored.digest,
                stored.status,
                stored.recorded_ms,
                stored.updated_ms
            ),
            (DIGEST, JournalStatus::Delivered, NOW, NOW + 1)
        );
        assert!(
            journal
                .lookup(&AgentId::generate(), ROUTE, MESSAGE)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_identity_keeps_its_newest_records_up_to_the_cap() {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        let identity = AgentId::generate();
        let other = AgentId::generate();
        journal.record(&entry(other, MESSAGE, DIGEST, NOW)).unwrap();
        journal
            .database
            .connection()
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?2)
                 INSERT INTO mail_journal
                 (identity, sender_route, message_id, digest, status, recorded_ms, updated_ms)
                 SELECT ?1, ?3, CAST(i AS TEXT), ?4, 'delivered', ?5, ?5 FROM n",
                rusqlite::params![
                    identity.to_string(),
                    MAX_JOURNAL_PER_IDENTITY as i64,
                    ROUTE,
                    DIGEST.as_slice(),
                    NOW as i64
                ],
            )
            .unwrap();
        journal
            .record(&entry(identity, MESSAGE, DIGEST, NOW))
            .unwrap();
        assert!(journal.lookup(&identity, ROUTE, "0").unwrap().is_none());
        assert!(journal.lookup(&identity, ROUTE, "1").unwrap().is_some());
        assert!(journal.lookup(&identity, ROUTE, MESSAGE).unwrap().is_some());
        assert!(journal.lookup(&other, ROUTE, MESSAGE).unwrap().is_some());
    }

    fn held(identity: AgentId, digest: [u8; DIGEST_BYTES]) -> HeldEnvelope {
        HeldEnvelope {
            identity,
            sender_route: ROUTE.into(),
            message_id: MESSAGE.into(),
            digest,
            envelope: ENVELOPE.into(),
            held_ms: NOW,
            verdict: None,
        }
    }

    #[test_case(MESSAGE => Some(VERDICT.to_owned()); "kept_message")]
    #[test_case(ROUTE => None; "other_message")]
    fn a_screening_verdict_stays_with_the_kept_message(message: &str) -> Option<String> {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        let identity = AgentId::generate();
        journal.hold(&held(identity, DIGEST)).unwrap();
        let kept = journal
            .screened(&identity, ROUTE, message, VERDICT)
            .unwrap();
        assert_eq!(kept, message == MESSAGE);
        journal.held(&identity).unwrap()[0].verdict.clone()
    }

    #[test_case(JournalStatus::Held => 1; "held_keeps_it")]
    #[test_case(JournalStatus::Delivered => 0; "delivered_drops_it")]
    #[test_case(JournalStatus::Refused => 0; "refused_drops_it")]
    fn a_journaled_answer_settles_what_was_held(status: JournalStatus) -> usize {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        let identity = AgentId::generate();
        journal.hold(&held(identity, DIGEST)).unwrap();
        journal.hold(&held(identity, OTHER_DIGEST)).unwrap();
        assert_eq!(journal.held(&identity).unwrap(), [held(identity, DIGEST)]);
        journal
            .record(&JournalEntry {
                status,
                ..entry(identity, MESSAGE, DIGEST, NOW)
            })
            .unwrap();
        journal.held(&identity).unwrap().len()
    }

    fn owed(row: i64) -> OwedSettlement {
        OwedSettlement {
            row,
            nonce: NONCE.into(),
            outcome: OUTCOME.into(),
        }
    }

    #[test_case(DIGEST => vec![owed(QUEUE_ROW)]; "committed_answer_is_owed")]
    #[test_case(OTHER_DIGEST => Vec::<OwedSettlement>::new(); "mismatched_answer_owes_nothing")]
    fn a_journaled_answer_is_owed_until_acknowledged(
        digest: [u8; DIGEST_BYTES],
    ) -> Vec<OwedSettlement> {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        let identity = AgentId::generate();
        journal
            .record(&entry(identity, MESSAGE, DIGEST, NOW))
            .unwrap();
        journal
            .record(&JournalEntry {
                status: JournalStatus::Delivered,
                owed: Some(owed(QUEUE_ROW)),
                ..entry(identity, MESSAGE, digest, NOW)
            })
            .unwrap();
        let owed_now = journal.owed(&identity).unwrap();
        assert!(journal.owed(&AgentId::generate()).unwrap().is_empty());
        journal.acknowledged(&identity, QUEUE_ROW).unwrap();
        assert!(journal.owed(&identity).unwrap().is_empty());
        owed_now
    }

    fn owed_spend(turn_key: &str, node: Option<&str>, owed_ms: u64) -> OwedSpend {
        OwedSpend {
            turn_key: turn_key.into(),
            node: node.map(str::to_owned),
            spend: SPEND.into(),
            owed_ms,
        }
    }

    fn owed_keys(journal: &MailJournal, node: &str, now_ms: u64) -> Vec<String> {
        journal
            .owed_spends(node, now_ms)
            .unwrap()
            .into_iter()
            .map(|owed| owed.turn_key)
            .collect()
    }

    #[test]
    fn an_owed_spend_is_kept_once_per_turn_until_answered() {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        journal
            .owe_spend(&owed_spend(TURN_KEY, Some(NODE), NOW))
            .unwrap();
        journal
            .owe_spend(&owed_spend(TURN_KEY, Some(NODE), NOW + 1))
            .unwrap();
        journal
            .owe_spend(&owed_spend(UNLINKED_TURN_KEY, None, NOW + 2))
            .unwrap();
        journal
            .owe_spend(&owed_spend(OTHER_TURN_KEY, Some(OTHER_NODE), NOW + 3))
            .unwrap();
        assert_eq!(
            journal.owed_spends(NODE, NOW).unwrap(),
            [
                owed_spend(TURN_KEY, Some(NODE), NOW),
                owed_spend(UNLINKED_TURN_KEY, None, NOW + 2)
            ]
        );
        assert_eq!(
            owed_keys(&journal, OTHER_NODE, NOW),
            [UNLINKED_TURN_KEY, OTHER_TURN_KEY]
        );
        journal.spend_answered(TURN_KEY).unwrap();
        assert_eq!(owed_keys(&journal, NODE, NOW), [UNLINKED_TURN_KEY]);
    }

    #[test]
    fn owed_spend_keeps_the_newest_up_to_the_cap() {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        journal
            .database
            .connection()
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?1)
                 INSERT INTO spend_owed (turn_key, node, spend, owed_ms)
                 SELECT printf('%06d', i), ?2, ?3, ?4 + i FROM n",
                rusqlite::params![MAX_OWED_SPENDS as i64, NODE, SPEND, NOW as i64],
            )
            .unwrap();
        let newest = NOW + MAX_OWED_SPENDS as u64;
        let dropped = journal
            .owe_spend(&owed_spend(TURN_KEY, Some(NODE), newest))
            .unwrap();
        let kept = owed_keys(&journal, NODE, newest);
        assert_eq!(dropped, 1);
        assert_eq!(kept.len(), MAX_OWED_SPENDS);
        assert_eq!(kept.first().map(String::as_str), Some("000001"));
        assert_eq!(kept.last().map(String::as_str), Some(TURN_KEY));
    }

    #[test]
    fn owed_spend_the_hub_forgot_charging_is_dropped() {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        journal
            .owe_spend(&owed_spend(TURN_KEY, Some(NODE), NOW))
            .unwrap();
        let later = NOW + REPORT_RETENTION_MS;
        assert!(owed_keys(&journal, NODE, later).is_empty());
        let dropped = journal
            .owe_spend(&owed_spend(OTHER_TURN_KEY, Some(NODE), later))
            .unwrap();
        assert_eq!(dropped, 1);
        assert_eq!(owed_keys(&journal, NODE, later), [OTHER_TURN_KEY]);
    }

    #[test]
    fn a_session_binding_is_idempotent_and_fenced_by_generation() {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        let agent = AgentId::generate();
        let (first, second) = (SessionId::generate(), SessionId::generate());
        let none = Limits::default();
        let mut bind = |session, generation, now_ms| {
            let woken = woken(&agent, generation, &none);
            journal.bind_session(&woken, session, now_ms).unwrap()
        };
        let SessionBind::Bound(bound) = bind(&first, 2, NOW) else {
            panic!("first bind fenced");
        };
        assert_eq!(bind(&first, 2, NOW + 1), SessionBind::Bound(bound.clone()));
        assert_eq!(bind(&second, 2, NOW), SessionBind::Fenced(bound.clone()));
        assert_eq!(bind(&first, 1, NOW), SessionBind::Fenced(bound));
        assert!(matches!(
            bind(&second, 3, NOW),
            SessionBind::Bound(binding) if binding.session == second && binding.generation == 3
        ));
        assert_eq!(
            journal
                .agent_session(&agent)
                .unwrap()
                .map(|binding| binding.session),
            Some(second)
        );
    }

    #[test]
    fn a_conversation_is_held_to_the_limits_its_agent_last_woke_with() {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        let (agent, session) = (AgentId::generate(), SessionId::generate());
        let limits = |effort: &str| Limits {
            effort: Some(effort.to_owned()),
            ..Limits::default()
        };
        let held = |journal: &MailJournal| {
            let spaces = journal.database.spaces();
            let limits = spaces.agent_limits(session).unwrap();
            (limits, spaces.revision().unwrap())
        };
        let low = Some((NAME.to_owned(), limits("low")));
        let mut wake = |generation, limits| {
            let woken = woken(&agent, generation, &limits);
            journal.bind_session(&woken, &session, NOW).unwrap();
            held(&journal)
        };
        assert_eq!(wake(1, Limits::default()), (None, 0));
        assert_eq!(wake(2, limits("high")).1, 1);
        assert_eq!(wake(3, limits("low")), (low.clone(), 2));
        assert_eq!(wake(4, limits("low")), (low, 2));

        let lift = |given: &mut Limits| {
            *given = limits("medium");
            true
        };
        let rewritten = rewrite_limits(journal.database.connection(), ACTOR, lift).unwrap();
        assert_eq!(rewritten, 3);
        let medium = Some((NAME.to_owned(), limits("medium")));
        assert_eq!(held(&journal), (medium, 5));

        let none = Limits::default();
        journal
            .bind_session(&woken(&agent, 5, &none), &session, NOW)
            .unwrap();
        assert_eq!(held(&journal), (None, 6));
    }

    #[test]
    fn records_past_retention_go_on_the_next_write() {
        let (_temp, state) = fixture();
        let mut journal = MailJournal::open(&state).unwrap();
        let identity = AgentId::generate();
        journal
            .record(&entry(identity, MESSAGE, DIGEST, NOW))
            .unwrap();
        let later = NOW + JOURNAL_RETENTION_MS;
        journal
            .record(&entry(identity, ROUTE, DIGEST, later))
            .unwrap();
        assert!(journal.lookup(&identity, ROUTE, MESSAGE).unwrap().is_none());
        assert!(journal.lookup(&identity, ROUTE, ROUTE).unwrap().is_some());
    }
}
