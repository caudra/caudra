//! The receiving process's delivery journal: which hub deliveries an agent
//! already took, under which envelope digest, and what it answered. It lives
//! beside the conversation in the receiver's own database and is written in
//! the same transaction as the session save that admits the message, so a
//! redelivery after a crash is recognised exactly when the observation it
//! produced was committed. Nothing ties it to a session, so rewinding the
//! conversation keeps it.

use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::StateDir;
use crate::id::AgentId;
use crate::sessions::{SessionDatabase, SessionError, from_i64, to_i64};
use crate::workflow::{UnknownVariant, text_enum};

/// Schema 59.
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
"#;

pub const DIGEST_BYTES: usize = 32;
/// The hub retries queued mail for seven days; a day more covers clock skew
/// between the hub and this machine.
pub const JOURNAL_RETENTION_MS: u64 = 8 * 24 * 60 * 60 * 1000;
/// Ten times the hub's per-agent queue cap.
pub const MAX_JOURNAL_PER_IDENTITY: usize = 10_000;

const TIME_FIELD: &str = "mail_journal time";
const COUNT_FIELD: &str = "mail_journal count";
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalRecord {
    pub digest: EnvelopeDigest,
    pub status: JournalStatus,
    pub recorded_ms: u64,
    pub updated_ms: u64,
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
    Ok(if written == 0 {
        JournalWrite::DigestMismatch
    } else {
        JournalWrite::Recorded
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
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let written = record(&transaction, entry)?;
        transaction.commit()?;
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        DIGEST_BYTES, JOURNAL_RETENTION_MS, JournalEntry, JournalStatus, JournalWrite,
        MAX_JOURNAL_PER_IDENTITY, MailJournal, lookup, record,
    };
    use crate::StateDir;
    use crate::id::AgentId;
    use crate::sessions::SessionDatabase;

    const ROUTE: &str = "sender-route";
    const MESSAGE: &str = "message";
    const DIGEST: [u8; DIGEST_BYTES] = [1; DIGEST_BYTES];
    const OTHER_DIGEST: [u8; DIGEST_BYTES] = [2; DIGEST_BYTES];
    const NOW: u64 = 1_800_000_000_000;

    fn fixture() -> (TempDir, StateDir) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        (temp, state)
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
