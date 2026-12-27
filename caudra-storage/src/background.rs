use std::collections::HashSet;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::{
    StorageError,
    id::SessionId,
    sessions::{
        MAX_DECOMPRESSED_PAYLOAD_BYTES, MAX_SQLITE_VALUE_BYTES, RuntimeRetry, SessionDatabase,
        SessionError, compress_payload, decompress_payload,
        progress::{MIGRATION, MigrationEvent},
    },
    tool_outputs::ToolOutputRef,
};

pub const MAX_INVOCATIONS: usize = 128;
pub const MAX_HISTORY_PAGE: usize = 32;
pub const MAX_REPORTS: usize = 32;
pub const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SESSION_BYTES: usize = 64 * 1024 * 1024;
/// One task's transcript, kept beside its record so it never counts against
/// the record's size or the session's resident budget.
pub const MAX_TRANSCRIPT_BYTES: usize = MAX_DECOMPRESSED_PAYLOAD_BYTES;
/// Room a transcript row needs beside its blob: both keys, the byte count and
/// the record header, all far smaller than this.
const TRANSCRIPT_ROW_RESERVE_BYTES: usize = 1024 * 1024;
/// The largest compressed transcript a row can hold under the connection's
/// `SQLITE_LIMIT_LENGTH`, which bounds a whole row as well as each value.
pub const MAX_STORED_TRANSCRIPT_BYTES: usize =
    MAX_SQLITE_VALUE_BYTES as usize - TRANSCRIPT_ROW_RESERVE_BYTES;
const TRANSCRIPTS_TABLE: &str = "background_transcripts";
const TRANSCRIPT_FIELD: &str = "background transcript";
const RUNTIME_TRANSCRIPT_LOAD: &str = "background transcript load";
const JOB_EVENT_FIELD: &str = "job event provenance";
const INVALID_JOB_EVENT: &str =
    "job event does not match its recorded task, event, or owning invocation";
const RUNTIME_IDENTITY_LOOKUP: &str = "identity lookup";
const RUNTIME_BACKGROUND_SAVE: &str = "background record save";
const RUNTIME_BACKGROUND_ARCHIVE: &str = "background archive";
const RUNTIME_BACKGROUND_UNARCHIVE: &str = "background unarchive";
const RUNTIME_INTERRUPTED_LOOKUP: &str = "interrupted task lookup";
const RUNTIME_RECEIPT_LOOKUP: &str = "receipt lookup";
pub(crate) const TABLES: &str = r#"
CREATE TABLE background_tasks (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    invocation_id TEXT NOT NULL,
    payload TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    PRIMARY KEY(session_id, invocation_id)
) STRICT, WITHOUT ROWID;
CREATE TABLE background_receipts (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    event_id TEXT NOT NULL,
    PRIMARY KEY(session_id, event_id)
) STRICT, WITHOUT ROWID;
"#;
pub(crate) const ARCHIVE_SCHEMA: &str = r#"
ALTER TABLE background_tasks ADD COLUMN archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0, 1));
ALTER TABLE background_tasks ADD COLUMN last_sequence INTEGER NOT NULL DEFAULT 0;
UPDATE background_tasks SET last_sequence = max(json_extract(payload, '$.sequence'), coalesce((SELECT max(json_extract(value, '$.sequence')) FROM json_each(payload, '$.events')), 0));
CREATE INDEX background_sequence ON background_tasks(session_id, last_sequence DESC);
CREATE INDEX background_generation ON background_tasks(session_id, json_extract(payload, '$.generation') DESC);
CREATE INDEX background_task_history ON background_tasks(session_id, json_extract(payload, '$.task_id'), json_extract(payload, '$.sequence') DESC, invocation_id DESC);
CREATE INDEX background_owner_history ON background_tasks(session_id, coalesce(json_extract(payload, '$.owner.kind'), 'main'), json_extract(payload, '$.owner.invocation_id'), archived, json_extract(payload, '$.sequence') DESC, invocation_id DESC);
CREATE INDEX background_history ON background_tasks(session_id, archived, json_extract(payload, '$.sequence') DESC, invocation_id DESC);
CREATE INDEX background_task_version ON background_tasks(session_id, json_extract(payload, '$.task_id'), json_extract(payload, '$.request.call_id'), json_extract(payload, '$.sequence') DESC);
CREATE INDEX background_call_owner ON background_tasks(session_id, coalesce(json_extract(payload, '$.owner.kind'), 'main'), json_extract(payload, '$.owner.invocation_id'), json_extract(payload, '$.request.call_id'), json_extract(payload, '$.sequence') DESC);
"#;
/// Each agent task's latest transcript, a zstd-compressed JSON array of its
/// messages: the running checkpoint, then the settled run.
pub(crate) const TRANSCRIPTS: &str = r#"
CREATE TABLE background_transcripts (
    session_id    BLOB NOT NULL,
    invocation_id TEXT NOT NULL,
    payload       BLOB NOT NULL,
    byte_count    INTEGER NOT NULL,
    PRIMARY KEY(session_id, invocation_id),
    FOREIGN KEY(session_id, invocation_id)
        REFERENCES background_tasks(session_id, invocation_id)
        ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundCursor {
    pub sequence: u64,
    pub invocation_id: String,
}

#[derive(Debug)]
pub struct BackgroundPage {
    pub records: Vec<TaskRecord>,
    pub next: Option<BackgroundCursor>,
}

pub enum BackgroundLookup<'a> {
    Invocation(&'a str),
    Task {
        task_id: &'a str,
        version: Option<&'a str>,
    },
    Call {
        owner: &'a JobOwner,
        generation: Option<u64>,
        call_id: &'a str,
    },
}

pub(crate) const SESSION_BYTES: &str = "coalesce((SELECT sum(bytes) FROM background_tasks WHERE session_id = sessions.id), 0) + coalesce((SELECT sum(length(event_id)) FROM background_receipts WHERE session_id = sessions.id), 0) + coalesce((SELECT sum(byte_count) FROM background_transcripts WHERE session_id = sessions.id), 0)";

/// What a record's save does to its transcript.
#[derive(Debug, Clone)]
pub enum TranscriptWrite {
    Keep,
    /// Replaces it with this JSON array of messages.
    Save(StoredTranscript),
    Remove,
}

/// A transcript compressed into the form its row stores, which only exists
/// when that form fits the row, so a save can never be refused for its size.
#[derive(Debug, Clone)]
pub struct StoredTranscript {
    compressed: Vec<u8>,
    len: usize,
}

#[derive(Debug, Error)]
pub enum StoredTranscriptError {
    #[error("transcript is {len} bytes, over the {max} a task may keep")]
    TooLong { len: usize, max: usize },
    #[error("transcript of {len} bytes compresses to {stored}, over the {max} a row can hold")]
    TooLarge {
        len: usize,
        stored: usize,
        max: usize,
    },
    #[error(transparent)]
    Compression(#[from] SessionError),
}

impl StoredTranscript {
    pub fn text(&self) -> Result<String, SessionError> {
        decompress_payload(&self.compressed, TRANSCRIPT_FIELD)
    }

    pub fn new(text: &str) -> Result<Self, StoredTranscriptError> {
        Self::within(text, MAX_STORED_TRANSCRIPT_BYTES)
    }

    pub fn within(text: &str, max_stored: usize) -> Result<Self, StoredTranscriptError> {
        let len = text.len();
        if len > MAX_TRANSCRIPT_BYTES {
            return Err(StoredTranscriptError::TooLong {
                len,
                max: MAX_TRANSCRIPT_BYTES,
            });
        }
        let compressed = compress_payload(text)?;
        if compressed.len() > max_stored {
            return Err(StoredTranscriptError::TooLarge {
                len,
                stored: compressed.len(),
                max: max_stored,
            });
        }
        Ok(Self { compressed, len })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    #[default]
    Agent,
    Shell,
    Question,
    BrowserWait,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobOwner {
    #[default]
    Main,
    Child {
        invocation_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellJobMetadata {
    pub call_id: String,
    pub root_call_id: String,
    pub command: String,
    pub workdir: String,
    pub timeout_ms: u64,
    pub mode: String,
    /// The estimate the call started with, without its label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta: Option<String>,
}

/// A `question` the main agent asked without waiting for the answer.
/// `label` names it in lists and reminders, built from the question headers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionJobMetadata {
    pub call_id: String,
    pub root_call_id: String,
    pub label: String,
}

/// A browser tab the user took over, which the session waits to get back: their hold `hold` of
/// it. `run` names the browser run the takeover paused, if one did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserWaitMetadata {
    pub call_id: String,
    pub root_call_id: String,
    pub tab: String,
    #[serde(default)]
    pub hold: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "metadata", rename_all = "snake_case")]
pub enum JobPayload {
    #[default]
    Agent,
    Shell(ShellJobMetadata),
    Question(QuestionJobMetadata),
    BrowserWait(BrowserWaitMetadata),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskEvent {
    pub sequence: u64,
    pub event_id: String,
    pub call_id: String,
    pub body: String,
    pub terminal: bool,
    pub accepted: bool,
    pub suppressed: bool,
    /// Asks the owner whether a long-running shell, or a task whose model
    /// provider gives no answers, still deserves the wait. Delivered only
    /// while the job runs, and replaced rather than stacked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait_nudge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    #[serde(default)]
    pub payload: JobPayload,
    #[serde(default)]
    pub owner: JobOwner,
    pub created_at: u64,
    pub updated_at: u64,
    pub sequence: u64,
    pub task_id: String,
    pub invocation_id: String,
    pub root_call_id: String,
    pub generation: u64,
    pub state: String,
    pub background: bool,
    pub receipt_accepted: bool,
    pub mode: String,
    pub request: Value,
    pub outcome: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_ref: Option<ToolOutputRef>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub spec: Value,
    pub events: Vec<TaskEvent>,
}

impl TaskRecord {
    pub fn kind(&self) -> JobKind {
        match self.payload {
            JobPayload::Agent => JobKind::Agent,
            JobPayload::Shell(_) => JobKind::Shell,
            JobPayload::Question(_) => JobKind::Question,
            JobPayload::BrowserWait(_) => JobKind::BrowserWait,
        }
    }

    pub fn settled(&self) -> bool {
        !self.active()
            && self.outcome.is_some()
            && self
                .events
                .iter()
                .all(|event| event.accepted || event.suppressed)
            && (self.receipt_accepted
                || self.state == "interrupted"
                || self
                    .events
                    .iter()
                    .any(|event| event.terminal && event.suppressed))
    }

    pub fn active(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "running" | "cancelling")
    }
}

pub fn accept_owned_job_event(
    transaction: &Transaction<'_>,
    session: SessionId,
    owner: &JobOwner,
    message: &Value,
) -> Result<(), SessionError> {
    let Some(origin) = message.get("task_event") else {
        return Ok(());
    };
    let (Some(invocation), Some(task), Some(event)) = (
        origin.get("invocation_id").and_then(Value::as_str),
        origin.get("task_id").and_then(Value::as_str),
        origin.get("event_id").and_then(Value::as_str),
    ) else {
        return Ok(());
    };
    let payload: Option<String> = transaction
        .query_row(
            "SELECT payload FROM background_tasks WHERE session_id = ?1 AND invocation_id = ?2",
            params![session.as_bytes().as_slice(), invocation],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(());
    };
    SessionDatabase::validate_len("background task", payload.len(), MAX_RECORD_BYTES)?;
    let record: TaskRecord = serde_json::from_str(&payload).map_err(StorageError::from)?;
    if record.task_id != task
        || !record
            .events
            .iter()
            .any(|candidate| candidate.event_id == event)
    {
        return Err(SessionError::CorruptDatabaseValue {
            field: JOB_EVENT_FIELD,
            reason: INVALID_JOB_EVENT.into(),
        });
    }
    if record.owner != *owner {
        let historical_child = matches!((&record.owner, owner), (JobOwner::Child { .. }, JobOwner::Child { .. }))
            && transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM background_receipts WHERE session_id = ?1 AND event_id = ?2)",
                params![session.as_bytes().as_slice(), event], |row| row.get::<_, bool>(0),
            )?;
        return if historical_child {
            Ok(())
        } else {
            Err(SessionError::CorruptDatabaseValue {
                field: JOB_EVENT_FIELD,
                reason: INVALID_JOB_EVENT.into(),
            })
        };
    }
    transaction.execute(
        "INSERT OR IGNORE INTO background_receipts(session_id, event_id) VALUES (?1, ?2)",
        params![session.as_bytes().as_slice(), event],
    )?;
    Ok(())
}

impl SessionDatabase {
    pub fn task_identity_exists_runtime(
        &self,
        session: SessionId,
        task_id: &str,
        retry: &RuntimeRetry<'_>,
    ) -> Result<bool, SessionError> {
        self.connection().busy_timeout(Duration::ZERO)?;
        retry.run(RUNTIME_IDENTITY_LOOKUP, || {
            self.task_identity_exists(session, task_id)
        })
    }

    pub fn background_event_accepted_runtime(
        &self,
        session: SessionId,
        event_id: &str,
        retry: &RuntimeRetry<'_>,
    ) -> Result<bool, SessionError> {
        self.connection().busy_timeout(Duration::ZERO)?;
        retry.run(RUNTIME_RECEIPT_LOOKUP, || {
            self.background_event_accepted(session, event_id)
        })
    }

    pub fn background_accepted_events_runtime(
        &self,
        session: SessionId,
        event_ids: &[String],
        retry: &RuntimeRetry<'_>,
    ) -> Result<HashSet<String>, SessionError> {
        self.connection().busy_timeout(Duration::ZERO)?;
        retry.run(RUNTIME_RECEIPT_LOOKUP, || {
            self.background_accepted_events(session, event_ids)
        })
    }

    pub fn save_background_task_runtime(
        &self,
        session: SessionId,
        record: &TaskRecord,
        transcript: &TranscriptWrite,
        retry: &RuntimeRetry<'_>,
    ) -> Result<(), SessionError> {
        self.save_background_task_inner(session, record, transcript, Some(retry))
    }

    /// Interrupted records whose outcome holds an error, archived or not,
    /// newest first, so a restore can recheck why each one ended.
    pub fn interrupted_background_tasks_runtime(
        &self,
        session: SessionId,
        limit: usize,
        retry: &RuntimeRetry<'_>,
    ) -> Result<Vec<TaskRecord>, SessionError> {
        self.connection().busy_timeout(Duration::ZERO)?;
        retry.run(RUNTIME_INTERRUPTED_LOOKUP, || {
            let mut statement = self.connection().prepare(
                "SELECT payload FROM background_tasks WHERE session_id = ?1 AND json_extract(payload, '$.state') = 'interrupted' AND json_type(payload, '$.outcome.error') = 'text' ORDER BY json_extract(payload, '$.sequence') DESC, invocation_id DESC LIMIT ?2",
            )?;
            statement
                .query_map(
                    params![session.as_bytes().as_slice(), limit as i64],
                    |row| row.get::<_, String>(0),
                )?
                .map(|row| Self::decode_background_task(&row?))
                .collect()
        })
    }

    /// Returns an archived invocation to the resident set unchanged, so a
    /// save can settle it again. Returns whether it was archived.
    pub fn unarchive_background_task_runtime(
        &self,
        session: SessionId,
        invocation_id: &str,
        retry: &RuntimeRetry<'_>,
    ) -> Result<bool, SessionError> {
        self.runtime_transaction(retry, RUNTIME_BACKGROUND_UNARCHIVE, Some(session), |transaction| {
            let changed = transaction.execute(
                "UPDATE background_tasks SET archived = 0 WHERE session_id = ?1 AND invocation_id = ?2 AND archived = 1",
                params![session.as_bytes().as_slice(), invocation_id],
            )?;
            Ok(changed == 1)
        })
    }

    pub fn background_transcript_runtime(
        &self,
        session: SessionId,
        invocation_id: &str,
        retry: &RuntimeRetry<'_>,
    ) -> Result<Option<String>, SessionError> {
        self.connection().busy_timeout(Duration::ZERO)?;
        retry.run(RUNTIME_TRANSCRIPT_LOAD, || {
            self.background_transcript(session, invocation_id)
        })
    }

    /// The JSON array of messages an agent task last saved, archived or not.
    pub fn background_transcript(
        &self,
        session: SessionId,
        invocation_id: &str,
    ) -> Result<Option<String>, SessionError> {
        let stored: Option<Vec<u8>> = self
            .connection()
            .query_row(
                "SELECT payload FROM background_transcripts WHERE session_id = ?1 AND invocation_id = ?2",
                params![session.as_bytes().as_slice(), invocation_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        let transcript = decompress_payload(&stored, TRANSCRIPT_FIELD)?;
        Self::validate_len(TRANSCRIPT_FIELD, transcript.len(), MAX_TRANSCRIPT_BYTES)?;
        Ok(Some(transcript))
    }

    pub fn task_identity_exists(
        &self,
        session: SessionId,
        task_id: &str,
    ) -> Result<bool, SessionError> {
        Ok(self.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM subagent_streams WHERE session_id = ?1 AND subagent_id = ?2)
             OR EXISTS(SELECT 1 FROM subagents WHERE session_id = ?1 AND tool_use_id = ?2)
             OR EXISTS(SELECT 1 FROM background_tasks WHERE session_id = ?1 AND json_extract(payload, '$.task_id') = ?2)
             OR EXISTS(SELECT 1 FROM job_owner_checkpoints WHERE session_id = ?1 AND task_id = ?2)",
            params![session.as_bytes().as_slice(), task_id],
            |row| row.get(0),
        )?)
    }

    /// Compatibility detail window. Use resident records for restore and history pages for browsing.
    pub fn background_tasks(&self, session: SessionId) -> Result<Vec<TaskRecord>, SessionError> {
        let mut statement = self.connection().prepare(
            "SELECT payload FROM background_tasks WHERE session_id = ?1 ORDER BY json_extract(payload, '$.sequence') DESC, invocation_id DESC LIMIT ?2",
        )?;
        let mut rows = statement.query(params![
            session.as_bytes().as_slice(),
            MAX_INVOCATIONS as i64
        ])?;
        let mut records = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let payload: String = row.get(0)?;
            if bytes + payload.len() > MAX_SESSION_BYTES {
                break;
            }
            bytes += payload.len();
            records.push(Self::decode_background_task(&payload)?);
        }
        Ok(records)
    }

    /// Every record, archived or not, of a task in `task_ids` that a call in
    /// `call_ids` started, oldest first: what a fork keeps of `session`'s tasks.
    pub fn background_tasks_of_calls(
        &self,
        session: SessionId,
        task_ids: &HashSet<String>,
        call_ids: &HashSet<String>,
    ) -> Result<Vec<TaskRecord>, SessionError> {
        let task_ids = serde_json::to_string(task_ids).map_err(StorageError::from)?;
        let call_ids = serde_json::to_string(call_ids).map_err(StorageError::from)?;
        let mut statement = self.connection().prepare(
            "SELECT payload FROM background_tasks WHERE session_id = ?1 AND json_extract(payload, '$.task_id') IN (SELECT value FROM json_each(?2)) AND json_extract(payload, '$.request.call_id') IN (SELECT value FROM json_each(?3)) ORDER BY json_extract(payload, '$.sequence'), invocation_id",
        )?;
        statement
            .query_map(
                params![session.as_bytes().as_slice(), task_ids, call_ids],
                |row| row.get::<_, String>(0),
            )?
            .map(|row| Self::decode_background_task(&row?))
            .collect()
    }

    pub fn background_resident_tasks(
        &self,
        session: SessionId,
    ) -> Result<Vec<TaskRecord>, SessionError> {
        let (count, bytes): (u32, u32) = self.connection().query_row(
            "SELECT count(*), coalesce(sum(bytes), 0) FROM background_tasks WHERE session_id = ?1 AND archived = 0",
            params![session.as_bytes().as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Self::validate_len(
            "background resident invocations",
            count as usize,
            MAX_INVOCATIONS,
        )?;
        Self::validate_len(
            "background resident bytes",
            bytes as usize,
            MAX_SESSION_BYTES,
        )?;
        let mut statement = self.connection().prepare(
            "SELECT payload FROM background_tasks WHERE session_id = ?1 AND archived = 0 ORDER BY json_extract(payload, '$.sequence'), invocation_id",
        )?;
        statement
            .query_map(params![session.as_bytes().as_slice()], |row| {
                row.get::<_, String>(0)
            })?
            .map(|row| Self::decode_background_task(&row?))
            .collect()
    }

    fn decode_background_task(payload: &str) -> Result<TaskRecord, SessionError> {
        Self::validate_len("background task", payload.len(), MAX_RECORD_BYTES)?;
        Ok(serde_json::from_str(payload).map_err(StorageError::from)?)
    }

    pub fn background_restore_runtime(
        &self,
        session: SessionId,
        retry: &RuntimeRetry<'_>,
    ) -> Result<(Vec<TaskRecord>, (u64, u64)), SessionError> {
        self.connection().busy_timeout(Duration::ZERO)?;
        retry.run("background restore", || {
            Ok((
                self.background_resident_tasks(session)?,
                self.background_watermarks(session)?,
            ))
        })
    }

    pub fn background_watermarks(&self, session: SessionId) -> Result<(u64, u64), SessionError> {
        let (generation, sequence): (i64, i64) = self.connection().query_row(
            "SELECT coalesce((SELECT max(json_extract(payload, '$.generation')) FROM background_tasks WHERE session_id = ?1), 0), coalesce((SELECT max(last_sequence) FROM background_tasks WHERE session_id = ?1), 0)",
            params![session.as_bytes().as_slice()], |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((unsigned_integer(generation)?, unsigned_integer(sequence)?))
    }

    pub fn background_lookup_runtime(
        &self,
        session: SessionId,
        lookup: BackgroundLookup<'_>,
        retry: &RuntimeRetry<'_>,
    ) -> Result<Option<TaskRecord>, SessionError> {
        self.connection().busy_timeout(Duration::ZERO)?;
        retry.run("background history lookup", || {
            self.background_lookup(session, &lookup)
        })
    }

    pub fn background_lookup(
        &self,
        session: SessionId,
        lookup: &BackgroundLookup<'_>,
    ) -> Result<Option<TaskRecord>, SessionError> {
        let payload: Option<String> = match lookup {
            BackgroundLookup::Invocation(invocation) => self.connection().query_row(
                "SELECT payload FROM background_tasks WHERE session_id = ?1 AND invocation_id = ?2",
                params![session.as_bytes().as_slice(), invocation], |row| row.get(0),
            ).optional()?,
            BackgroundLookup::Task { task_id, version } => self.connection().query_row(
                "SELECT payload FROM background_tasks WHERE session_id = ?1 AND json_extract(payload, '$.task_id') = ?2 AND (?3 IS NULL OR json_extract(payload, '$.request.call_id') = ?3) ORDER BY json_extract(payload, '$.sequence') DESC, invocation_id DESC LIMIT 1",
                params![session.as_bytes().as_slice(), task_id, version], |row| row.get(0),
            ).optional()?,
            BackgroundLookup::Call { owner, generation, call_id } => {
                let generation = generation.map(sql_integer).transpose()?;
                let (kind, invocation) = match owner {
                    JobOwner::Main => ("main", None),
                    JobOwner::Child { invocation_id } => ("child", Some(invocation_id.as_str())),
                };
                self.connection().query_row(
                    "SELECT payload FROM background_tasks WHERE session_id = ?1 AND coalesce(json_extract(payload, '$.owner.kind'), 'main') = ?2 AND json_extract(payload, '$.owner.invocation_id') IS ?3 AND json_extract(payload, '$.request.call_id') = ?4 AND (?5 IS NULL OR json_extract(payload, '$.generation') = ?5) ORDER BY json_extract(payload, '$.sequence') DESC, invocation_id DESC LIMIT 1",
                    params![session.as_bytes().as_slice(), kind, invocation, call_id, generation], |row| row.get(0),
                ).optional()?
            }
        };
        payload
            .as_deref()
            .map(Self::decode_background_task)
            .transpose()
    }

    pub fn background_history_runtime(
        &self,
        session: SessionId,
        before: Option<&BackgroundCursor>,
        limit: usize,
        scope: Option<(&JobOwner, Option<u64>)>,
        retry: &RuntimeRetry<'_>,
    ) -> Result<BackgroundPage, SessionError> {
        self.connection().busy_timeout(Duration::ZERO)?;
        retry.run("background history page", || {
            self.background_history(
                session,
                before,
                limit,
                scope.map(|(owner, _)| owner),
                scope.and_then(|(_, generation)| generation),
            )
        })
    }

    /// Bounded cold summaries; payloads, report bodies and transcripts stay on disk.
    pub fn background_history(
        &self,
        session: SessionId,
        before: Option<&BackgroundCursor>,
        limit: usize,
        owner: Option<&JobOwner>,
        generation: Option<u64>,
    ) -> Result<BackgroundPage, SessionError> {
        let limit = limit.clamp(1, MAX_HISTORY_PAGE);
        let sequence = before
            .map(|cursor| sql_integer(cursor.sequence))
            .transpose()?;
        let generation = generation.map(sql_integer).transpose()?;
        let (kind, invocation) = match owner {
            None => (None, None),
            Some(JobOwner::Main) => (Some("main"), None),
            Some(JobOwner::Child { invocation_id }) => {
                (Some("child"), Some(invocation_id.as_str()))
            }
        };
        let mut statement = self.connection().prepare(
            "SELECT json_set(json_remove(payload, '$.spec'), '$.outcome', NULL, '$.events', json('[]'), '$.request', json_object('call_id', json_extract(payload, '$.request.call_id'), 'label', substr(json_extract(payload, '$.request.label'), 1, 4096), 'owner_call_id', json_extract(payload, '$.request.owner_call_id'), 'owner_task_id', json_extract(payload, '$.request.owner_task_id'), 'duration_ms', json_extract(payload, '$.outcome.duration_ms'))) FROM background_tasks WHERE session_id = ?1 AND archived = 1 AND (?2 IS NULL OR (json_extract(payload, '$.sequence'), invocation_id) < (?2, ?3)) AND (?4 IS NULL OR (coalesce(json_extract(payload, '$.owner.kind'), 'main') = ?4 AND json_extract(payload, '$.owner.invocation_id') IS ?5)) AND (?6 IS NULL OR json_extract(payload, '$.generation') = ?6) ORDER BY json_extract(payload, '$.sequence') DESC, invocation_id DESC LIMIT ?7",
        )?;
        let mut rows = statement.query(params![
            session.as_bytes().as_slice(),
            sequence,
            before.map(|cursor| cursor.invocation_id.as_str()),
            kind,
            invocation,
            generation,
            (limit + 1) as i64
        ])?;
        let mut records = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        while let Some(row) = rows.next()? {
            let payload: String = row.get(0)?;
            if records.len() == limit
                || (!records.is_empty() && bytes + payload.len() > MAX_RECORD_BYTES)
            {
                more = true;
                break;
            }
            bytes += payload.len();
            records.push(Self::decode_background_task(&payload)?);
        }
        let next = records
            .last()
            .filter(|_| more)
            .map(|record| BackgroundCursor {
                sequence: record.sequence,
                invocation_id: record.invocation_id.clone(),
            });
        Ok(BackgroundPage { records, next })
    }

    pub fn archive_background_task_runtime(
        &self,
        session: SessionId,
        record: &TaskRecord,
        retry: &RuntimeRetry<'_>,
    ) -> Result<bool, SessionError> {
        if !record.settled() {
            return Ok(false);
        }
        let payload = serde_json::to_string(record).map_err(StorageError::from)?;
        self.runtime_transaction(retry, RUNTIME_BACKGROUND_ARCHIVE, Some(session), |transaction| {
            let changed = transaction.execute(
                "UPDATE background_tasks SET archived = 1 WHERE session_id = ?1 AND invocation_id = ?2 AND payload = ?3",
                params![session.as_bytes().as_slice(), record.invocation_id, payload],
            )?;
            Ok(changed == 1)
        })
    }

    /// Saves `record`, keeping whatever transcript it already has.
    pub fn save_background_task(
        &self,
        session: SessionId,
        record: &TaskRecord,
    ) -> Result<(), SessionError> {
        self.save_background_task_inner(session, record, &TranscriptWrite::Keep, None)
    }

    /// Saves every record in one transaction, so all of them commit or none
    /// does.
    pub fn save_background_tasks_runtime(
        &self,
        session: SessionId,
        saves: &[(&TaskRecord, &TranscriptWrite)],
        retry: &RuntimeRetry<'_>,
    ) -> Result<(), SessionError> {
        let saves = saves
            .iter()
            .map(|(record, transcript)| TaskSave::new(record, transcript))
            .collect::<Result<Vec<_>, _>>()?;
        self.runtime_transaction(
            retry,
            RUNTIME_BACKGROUND_SAVE,
            Some(session),
            |transaction| {
                saves
                    .iter()
                    .try_for_each(|save| save.write(transaction, session))
            },
        )
    }

    fn save_background_task_inner(
        &self,
        session: SessionId,
        record: &TaskRecord,
        transcript: &TranscriptWrite,
        retry: Option<&RuntimeRetry<'_>>,
    ) -> Result<(), SessionError> {
        if let Some(retry) = retry {
            return self.save_background_tasks_runtime(session, &[(record, transcript)], retry);
        }
        let save = TaskSave::new(record, transcript)?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        save.write(&transaction, session)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn background_event_accepted(
        &self,
        session: SessionId,
        event_id: &str,
    ) -> Result<bool, SessionError> {
        Ok(self
            .connection()
            .query_row(
                "SELECT 1 FROM background_receipts WHERE session_id = ?1 AND event_id = ?2",
                params![session.as_bytes().as_slice(), event_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn background_accepted_events(
        &self,
        session: SessionId,
        event_ids: &[String],
    ) -> Result<HashSet<String>, SessionError> {
        Self::validate_len(
            "background receipt lookup",
            event_ids.len(),
            MAX_INVOCATIONS * (MAX_REPORTS + 1),
        )?;
        let transaction = self.connection().unchecked_transaction()?;
        let mut accepted = HashSet::new();
        {
            let mut query = transaction.prepare(
                "SELECT 1 FROM background_receipts WHERE session_id = ?1 AND event_id = ?2",
            )?;
            for event_id in event_ids {
                if query
                    .query_row(params![session.as_bytes().as_slice(), event_id], |_| Ok(()))
                    .optional()?
                    .is_some()
                {
                    accepted.insert(event_id.clone());
                }
            }
        }
        transaction.commit()?;
        Ok(accepted)
    }
}

/// One record's save, encoded and checked before its transaction opens.
struct TaskSave<'a> {
    record: &'a TaskRecord,
    payload: String,
    /// `None` keeps the transcript; `Some(None)` removes it.
    transcript: Option<Option<(&'a Vec<u8>, usize)>>,
    last_sequence: i64,
}

impl<'a> TaskSave<'a> {
    fn new(record: &'a TaskRecord, transcript: &'a TranscriptWrite) -> Result<Self, SessionError> {
        let payload = serde_json::to_string(record).map_err(StorageError::from)?;
        SessionDatabase::validate_len("background task", payload.len(), MAX_RECORD_BYTES)?;
        let transcript = match transcript {
            TranscriptWrite::Keep => None,
            TranscriptWrite::Save(stored) => Some(Some((&stored.compressed, stored.len))),
            TranscriptWrite::Remove => Some(None),
        };
        let last_sequence = sql_integer(
            record
                .events
                .iter()
                .map(|event| event.sequence)
                .max()
                .unwrap_or_default()
                .max(record.sequence),
        )?;
        Ok(Self {
            record,
            payload,
            transcript,
            last_sequence,
        })
    }

    fn write(&self, transaction: &Transaction<'_>, session: SessionId) -> Result<(), SessionError> {
        let Self {
            record,
            payload,
            transcript,
            last_sequence,
        } = self;
        let count: i64 = transaction.query_row(
            "SELECT count(*) FROM background_tasks WHERE session_id = ?1 AND archived = 0 AND invocation_id != ?2",
            params![session.as_bytes().as_slice(), record.invocation_id],
            |row| row.get(0),
        )?;
        SessionDatabase::validate_len(
            "background resident invocations",
            count as usize + 1,
            MAX_INVOCATIONS,
        )?;
        let bytes: u32 = transaction.query_row("SELECT coalesce(sum(bytes), 0) FROM background_tasks WHERE session_id = ?1 AND archived = 0 AND invocation_id != ?2", params![session.as_bytes().as_slice(), record.invocation_id], |row| row.get(0))?;
        SessionDatabase::validate_len(
            "background resident bytes",
            (bytes as usize).saturating_add(payload.len()),
            MAX_SESSION_BYTES,
        )?;
        let changed = transaction.execute(
            "INSERT INTO background_tasks(session_id, invocation_id, payload, bytes, last_sequence) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(session_id, invocation_id) DO UPDATE SET payload = excluded.payload, bytes = excluded.bytes, last_sequence = excluded.last_sequence WHERE background_tasks.archived = 0",
            params![session.as_bytes().as_slice(), record.invocation_id, payload, payload.len() as i64, last_sequence],
        )?;
        if changed != 1 {
            return Err(SessionError::CorruptDatabaseValue {
                field: "background archive",
                reason: "archived invocations are read-only".into(),
            });
        }
        match transcript {
            None => {}
            Some(Some((stored, bytes))) => {
                transaction.execute(
                    "INSERT INTO background_transcripts(session_id, invocation_id, payload, byte_count) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(session_id, invocation_id) DO UPDATE SET payload = excluded.payload, byte_count = excluded.byte_count",
                    params![session.as_bytes().as_slice(), record.invocation_id, stored, *bytes as i64],
                )?;
            }
            Some(None) => {
                transaction.execute(
                    "DELETE FROM background_transcripts WHERE session_id = ?1 AND invocation_id = ?2",
                    params![session.as_bytes().as_slice(), record.invocation_id],
                )?;
            }
        }
        Ok(())
    }
}

fn sql_integer(value: u64) -> Result<i64, SessionError> {
    i64::try_from(value).map_err(|error| SessionError::CorruptDatabaseValue {
        field: "background integer",
        reason: error.to_string(),
    })
}

fn unsigned_integer(value: i64) -> Result<u64, SessionError> {
    u64::try_from(value).map_err(|error| SessionError::CorruptDatabaseValue {
        field: "background integer",
        reason: error.to_string(),
    })
}

/// Moves every record's inline `history` into [`TRANSCRIPTS`]. Each record is
/// re-encoded as the runtime writes it, so an archive's compare-and-set still
/// matches, and rows move one at a time so memory stays flat.
pub(crate) fn move_transcripts(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    let keys = transaction
        .prepare("SELECT session_id, invocation_id FROM background_tasks WHERE json_type(payload, '$.history') IS NOT NULL")?
        .query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut select = transaction.prepare(
        "SELECT payload FROM background_tasks WHERE session_id = ?1 AND invocation_id = ?2",
    )?;
    let mut update = transaction.prepare(
        "UPDATE background_tasks SET payload = ?3, bytes = ?4 WHERE session_id = ?1 AND invocation_id = ?2",
    )?;
    let mut insert = transaction.prepare(
        "INSERT INTO background_transcripts(session_id, invocation_id, payload, byte_count) VALUES (?1, ?2, ?3, ?4)",
    )?;
    let total = keys.len() as u64;
    let report = |done| {
        MIGRATION.report(MigrationEvent::Rewrite {
            table: TRANSCRIPTS_TABLE,
            done,
            total,
        })
    };
    report(0);
    for (done, (session, invocation)) in (1..).zip(keys) {
        let payload: String = select.query_row(params![session, invocation], |row| row.get(0))?;
        let mut value: Value = serde_json::from_str(&payload).map_err(StorageError::from)?;
        let history = value
            .as_object_mut()
            .and_then(|fields| fields.remove("history"))
            .unwrap_or_default();
        let payload = match serde_json::from_value::<TaskRecord>(value.clone()) {
            Ok(record) => serde_json::to_string(&record).map_err(StorageError::from)?,
            Err(_) => value.to_string(),
        };
        update.execute(params![session, invocation, payload, payload.len() as i64])?;
        if history.is_array() {
            let transcript = history.to_string();
            insert.execute(params![
                session,
                invocation,
                compress_payload(&transcript)?,
                transcript.len() as i64
            ])?;
        }
        report(done);
    }
    Ok(())
}

/// Stores `records`, a fork's versions of `source`'s records, as `target`'s,
/// each archived as `source` keeps it, with the transcript, receipts and
/// result output `source` holds for it.
pub(crate) fn copy_background_tasks(
    transaction: &Transaction<'_>,
    source: SessionId,
    target: SessionId,
    records: &[TaskRecord],
) -> Result<(), SessionError> {
    let (from, to) = (source.as_bytes().as_slice(), target.as_bytes().as_slice());
    for record in records {
        let TaskSave {
            payload,
            last_sequence,
            ..
        } = TaskSave::new(record, &TranscriptWrite::Keep)?;
        let copied = transaction.execute(
            "INSERT INTO background_tasks(session_id, invocation_id, payload, bytes, last_sequence, archived) SELECT ?2, invocation_id, ?3, ?4, ?5, archived FROM background_tasks WHERE session_id = ?1 AND invocation_id = ?6",
            params![from, to, payload, payload.len() as i64, last_sequence, record.invocation_id],
        )?;
        if copied != 1 {
            return Err(StorageError::NotFound(format!(
                "background task {} of session {source}",
                record.invocation_id
            ))
            .into());
        }
        transaction.execute(
            "INSERT INTO background_transcripts(session_id, invocation_id, payload, byte_count) SELECT ?2, invocation_id, payload, byte_count FROM background_transcripts WHERE session_id = ?1 AND invocation_id = ?3",
            params![from, to, record.invocation_id],
        )?;
        for event in &record.events {
            transaction.execute(
                "INSERT OR IGNORE INTO background_receipts(session_id, event_id) SELECT ?2, event_id FROM background_receipts WHERE session_id = ?1 AND event_id = ?3",
                params![from, to, event.event_id],
            )?;
        }
        if let Some(output) = &record.output_ref {
            transaction.execute(
                "INSERT OR IGNORE INTO saved_tool_outputs(session_id, output_id, created_at, byte_count, payload) SELECT ?2, output_id, created_at, byte_count, payload FROM saved_tool_outputs WHERE session_id = ?1 AND output_id = ?3",
                params![from, to, output.id.as_str()],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn protects_session(
    connection: &Connection,
    session: SessionId,
) -> Result<bool, SessionError> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM background_tasks WHERE session_id = ?1 AND archived = 0 AND (json_extract(payload, '$.state') IN ('queued', 'running', 'cancelling') OR EXISTS(SELECT 1 FROM json_each(payload, '$.events') WHERE json_extract(value, '$.accepted') = 0 AND json_extract(value, '$.suppressed') = 0)))",
        params![session.as_bytes().as_slice()], |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use rusqlite::{ErrorCode, Transaction, TransactionBehavior, params};
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use std::cell::{Cell, RefCell};
    use std::slice::from_ref;
    use std::sync::{Arc, Mutex};
    use test_case::test_case;

    use super::{
        JobKind, JobOwner, JobPayload, MAX_STORED_TRANSCRIPT_BYTES, MAX_TRANSCRIPT_BYTES,
        ShellJobMetadata, StoredTranscript, StoredTranscriptError, TaskEvent, TaskRecord,
        TranscriptWrite, accept_owned_job_event,
    };
    use crate::{
        StateDir,
        id::SessionId,
        sessions::{
            MAX_SQLITE_VALUE_BYTES, RuntimeRetry, Session, SessionDatabase, SessionError,
            SessionLease, TitleSource,
            progress::{MIGRATION, MigrationEvent},
        },
        tool_outputs::{ToolOutputStore, UNREFERENCED_OUTPUT_GRACE},
    };

    const TASK: &str = "task";
    const INVOCATION: &str = "invocation";
    const EVENT: &str = "event";
    const MODEL: &str = "test/model";
    const CWD: &str = "/project";
    const CHILD: &str = "exact-child-invocation";
    const OTHER_CHILD: &str = "other-child-invocation";
    const LEGACY_HISTORY: &str = r#"["legacy"]"#;
    const EVERY_TASK_COUNTED: &str = "the transcript move must count every task it moves";
    const NOISE_ALPHABET: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const SMALL_ROW_BYTES: usize = 4096;
    const SMALL_TRANSCRIPT_BYTES: usize = 2 * SMALL_ROW_BYTES;
    const LONG_INVOCATION_BYTES: usize = 1024;

    #[derive(Clone, Serialize, Deserialize)]
    struct TestMessage {
        task_event: Value,
    }

    impl TitleSource for TestMessage {
        fn first_user_text(&self) -> Option<&str> {
            None
        }
    }

    type TestSession = Session<TestMessage, Value, Value>;

    fn record() -> TaskRecord {
        TaskRecord {
            payload: Default::default(),
            owner: Default::default(),
            created_at: 1,
            updated_at: 1,
            sequence: 1,
            task_id: TASK.into(),
            invocation_id: INVOCATION.into(),
            root_call_id: TASK.into(),
            generation: 1,
            state: "succeeded".into(),
            background: true,
            receipt_accepted: true,
            mode: "build".into(),
            request: json!({}),
            outcome: Some(json!({"success":true})),
            output_ref: None,
            spec: json!({}),
            events: vec![TaskEvent {
                sequence: 2,
                event_id: EVENT.into(),
                call_id: INVOCATION.into(),
                body: TASK.into(),
                terminal: true,
                accepted: false,
                suppressed: false,
                wait_nudge: false,
            }],
        }
    }

    /// Base64-like text that compresses no better than inline image data.
    fn noise(len: usize) -> String {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                NOISE_ALPHABET[(state % NOISE_ALPHABET.len() as u64) as usize] as char
            })
            .collect()
    }

    #[test]
    fn a_transcript_that_compresses_past_its_row_is_refused() {
        let refused = StoredTranscript::within(&noise(SMALL_TRANSCRIPT_BYTES), SMALL_ROW_BYTES);

        assert!(matches!(
            refused,
            Err(StoredTranscriptError::TooLarge { len: SMALL_TRANSCRIPT_BYTES, stored, max: SMALL_ROW_BYTES })
                if stored > SMALL_ROW_BYTES
        ));
    }

    #[test]
    fn a_transcript_longer_than_its_row_that_compresses_into_it_is_kept() {
        let text = "x".repeat(SMALL_TRANSCRIPT_BYTES);

        assert!(StoredTranscript::within(&text, SMALL_ROW_BYTES).is_ok());
    }

    #[test]
    fn a_transcript_past_what_a_task_may_keep_is_refused_before_compressing() {
        let text = "x".repeat(MAX_TRANSCRIPT_BYTES + 1);

        assert!(matches!(
            StoredTranscript::new(&text),
            Err(StoredTranscriptError::TooLong { len, max: MAX_TRANSCRIPT_BYTES })
                if len == MAX_TRANSCRIPT_BYTES + 1
        ));
    }

    #[test]
    fn the_largest_stored_transcript_fits_its_row_under_the_connection_limit() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let database = SessionDatabase::open(&dir).unwrap();
        let mut task = record();
        task.invocation_id = "i".repeat(LONG_INVOCATION_BYTES);
        database.save_background_task(session.id, &task).unwrap();
        let insert = |bytes: usize| {
            database.connection().execute(
                "INSERT OR REPLACE INTO background_transcripts(session_id, invocation_id, payload, byte_count) VALUES (?1, ?2, ?3, ?4)",
                params![session.id.as_bytes().as_slice(), task.invocation_id, vec![0_u8; bytes], bytes as i64],
            )
        };

        insert(MAX_STORED_TRANSCRIPT_BYTES).unwrap();
        let refused = insert(MAX_SQLITE_VALUE_BYTES as usize + 1).unwrap_err();

        assert_eq!(refused.sqlite_error_code(), Some(ErrorCode::TooBig));
    }

    #[test]
    fn a_transcript_larger_than_any_record_is_kept_beside_it_and_goes_with_it() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let database = SessionDatabase::open(&dir).unwrap();
        let retry = RuntimeRetry::new(None, &|| false);
        let transcript = json!(["x".repeat(super::MAX_RECORD_BYTES)]).to_string();
        let saved = |write| {
            database
                .save_background_task_runtime(session.id, &record(), &write, &retry)
                .unwrap();
            database
                .background_transcript(session.id, INVOCATION)
                .unwrap()
        };

        assert_eq!(
            saved(TranscriptWrite::Save(
                StoredTranscript::new(&transcript).unwrap()
            ))
            .as_ref(),
            Some(&transcript)
        );
        assert_eq!(saved(TranscriptWrite::Keep).as_ref(), Some(&transcript));
        assert_eq!(saved(TranscriptWrite::Remove), None);
        saved(TranscriptWrite::Save(
            StoredTranscript::new(&transcript).unwrap(),
        ));
        database
            .connection()
            .execute(
                "DELETE FROM background_tasks WHERE invocation_id = ?1",
                [INVOCATION],
            )
            .unwrap();
        assert_eq!(
            database
                .background_transcript(session.id, INVOCATION)
                .unwrap(),
            None
        );
    }

    #[test]
    fn moving_transcripts_counts_each_task_it_moves() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let database = SessionDatabase::open(&dir).unwrap();
        database
            .save_background_task(session.id, &record())
            .unwrap();
        database
            .connection()
            .execute(
                "UPDATE background_tasks SET payload = json_set(payload, '$.history', json(?1))",
                [LEGACY_HISTORY],
            )
            .unwrap();
        let reported = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&reported);
        MIGRATION.set(move |event| {
            if let MigrationEvent::Rewrite { table, done, total } = event
                && table == super::TRANSCRIPTS_TABLE
            {
                sink.lock().unwrap().push((done, total));
            }
        });

        let transaction = database.connection().unchecked_transaction().unwrap();
        super::move_transcripts(&transaction).unwrap();
        transaction.commit().unwrap();
        MIGRATION.clear();

        assert_eq!(
            reported.lock().unwrap().as_slice(),
            &[(0, 1), (1, 1)],
            "{EVERY_TASK_COUNTED}"
        );
        assert_eq!(
            database
                .background_transcript(session.id, INVOCATION)
                .unwrap()
                .as_deref(),
            Some(LEGACY_HISTORY)
        );
    }

    #[test]
    fn archive_outlives_resident_limits_and_preserves_exact_versions_and_checkpoints() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let database = SessionDatabase::open(&dir).unwrap();
        let count = super::MAX_INVOCATIONS + super::MAX_HISTORY_PAGE;
        for index in 0..count {
            let retry = RuntimeRetry::new(None, &|| false);
            let mut task = record();
            task.invocation_id = format!("{INVOCATION}-{index}");
            task.sequence = index as u64 + 1;
            task.request = json!({"call_id": format!("{TASK}-{index}"), "label": TASK});
            task.events[0].suppressed = true;
            database
                .save_background_task_runtime(
                    session.id,
                    &task,
                    &TranscriptWrite::Save(
                        StoredTranscript::new(&json!([index]).to_string()).unwrap(),
                    ),
                    &retry,
                )
                .unwrap();
            database
                .checkpoint_job_owner(session.id, &task.invocation_id, TASK, &[json!(index)])
                .unwrap();
            assert!(
                database
                    .archive_background_task_runtime(session.id, &task, &retry)
                    .unwrap()
            );
            assert!(
                database
                    .archive_background_task_runtime(session.id, &task, &retry)
                    .unwrap()
            );
            assert!(
                database
                    .save_background_task_runtime(session.id, &task, &TranscriptWrite::Keep, &retry)
                    .is_err()
            );
        }
        drop(database);
        let mut database = SessionDatabase::open(&dir).unwrap();
        let retry = RuntimeRetry::new(None, &|| false);
        assert!(
            database
                .background_resident_tasks(session.id)
                .unwrap()
                .is_empty()
        );
        assert!(database.task_identity_exists(session.id, TASK).unwrap());
        let first_call = format!("{TASK}-0");
        let first = database
            .background_lookup_runtime(
                session.id,
                super::BackgroundLookup::Task {
                    task_id: TASK,
                    version: Some(&first_call),
                },
                &retry,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            database
                .background_transcript(session.id, &first.invocation_id)
                .unwrap(),
            Some(json!([0]).to_string())
        );
        let retried = database
            .background_lookup_runtime(
                session.id,
                super::BackgroundLookup::Call {
                    owner: &JobOwner::Main,
                    generation: None,
                    call_id: &first_call,
                },
                &retry,
            )
            .unwrap()
            .unwrap();
        assert_eq!(retried.invocation_id, first.invocation_id);
        assert_eq!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, &first.invocation_id, TASK)
                .unwrap(),
            Some(vec![json!(0)])
        );
        let mut cursor = None;
        let mut sequences = Vec::new();
        loop {
            let page = database
                .background_history_runtime(session.id, cursor.as_ref(), usize::MAX, None, &retry)
                .unwrap();
            assert!(page.records.len() <= super::MAX_HISTORY_PAGE);
            for task in page.records {
                assert!(task.outcome.is_none());
                sequences.push(task.sequence);
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(sequences, (1..=count as u64).rev().collect::<Vec<_>>());
        assert_eq!(
            database.background_watermarks(session.id).unwrap().1,
            count as u64
        );
        assert!(database.stats().unwrap().background_bytes > 0);
        database
            .delete(session.id, session.persisted_write_version())
            .unwrap();
        assert!(
            database
                .background_lookup(
                    session.id,
                    &super::BackgroundLookup::Invocation(&first.invocation_id)
                )
                .unwrap()
                .is_none()
        );
    }

    #[test_case(false; "pending_delivery")]
    #[test_case(true; "active_execution")]
    fn resident_capacity_is_not_an_archive_eviction_policy(active: bool) {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let database = SessionDatabase::open(&dir).unwrap();
        let retry = RuntimeRetry::new(None, &|| false);
        for index in 0..super::MAX_INVOCATIONS {
            let mut task = record();
            task.invocation_id = format!("{INVOCATION}-{index}");
            if active {
                task.state = "running".into();
            }
            database.save_background_task(session.id, &task).unwrap();
            assert!(
                !database
                    .archive_background_task_runtime(session.id, &task, &retry)
                    .unwrap()
            );
        }
        assert!(matches!(
            database.save_background_task(session.id, &record()),
            Err(SessionError::LimitExceeded {
                maximum: super::MAX_INVOCATIONS,
                ..
            })
        ));
        assert_eq!(
            database
                .background_resident_tasks(session.id)
                .unwrap()
                .len(),
            super::MAX_INVOCATIONS
        );
    }

    #[test]
    fn archive_retries_writer_acquisition_without_changing_payload() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let database = SessionDatabase::open(&dir).unwrap();
        let mut task = record();
        task.events[0].suppressed = true;
        database.save_background_task(session.id, &task).unwrap();
        let opening = RuntimeRetry::new(None, &|| false);
        let runtime = SessionDatabase::open_runtime(&dir, &opening).unwrap();
        let writer = RefCell::new(Some(
            Transaction::new_unchecked(database.connection(), TransactionBehavior::Immediate)
                .unwrap(),
        ));
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                writer.borrow_mut().take().unwrap().rollback().unwrap();
            }
            false
        };
        let retry = RuntimeRetry::new(None, &cancelled);
        assert!(
            runtime
                .archive_background_task_runtime(session.id, &task, &retry)
                .unwrap()
        );
        assert!(writer.borrow().is_none());
        let restored = runtime
            .background_lookup_runtime(
                session.id,
                super::BackgroundLookup::Invocation(INVOCATION),
                &retry,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(restored).unwrap(),
            serde_json::to_value(task).unwrap()
        );
    }

    #[test]
    fn runtime_save_retries_writer_acquisition_with_identical_record() {
        let temp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let opening = RuntimeRetry::new(None, &|| false);
        let runtime = SessionDatabase::open_runtime(&state, &opening).unwrap();
        let writer = RefCell::new(Some(
            Transaction::new_unchecked(database.connection(), TransactionBehavior::Immediate)
                .unwrap(),
        ));
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                writer.borrow_mut().take().unwrap().rollback().unwrap();
            }
            false
        };
        let retry = RuntimeRetry::new(None, &cancelled);
        let task = record();
        runtime
            .save_background_task_runtime(session.id, &task, &TranscriptWrite::Keep, &retry)
            .unwrap();
        assert!(writer.borrow().is_none());
        let records = runtime.background_tasks(session.id).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(
            serde_json::to_value(&records[0]).unwrap(),
            serde_json::to_value(task).unwrap()
        );
    }

    #[test]
    fn runtime_save_does_not_retry_commit_failure() {
        let temp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let opening = RuntimeRetry::new(None, &|| false);
        let runtime = SessionDatabase::open_runtime(&state, &opening).unwrap();
        runtime
            .connection()
            .pragma_update(None, "defer_foreign_keys", true)
            .unwrap();
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            false
        };
        let retry = RuntimeRetry::new(None, &cancelled);
        let missing_session = SessionId::generate();
        let result = runtime.save_background_task_runtime(
            missing_session,
            &record(),
            &TranscriptWrite::Keep,
            &retry,
        );
        assert!(
            matches!(result, Err(SessionError::Sqlite(error)) if error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation))
        );
        assert_eq!(checks.get(), 2);
        assert!(
            runtime
                .background_tasks(missing_session)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn legacy_task_record_defaults_to_no_output_reference() {
        let value = serde_json::to_value(record()).unwrap();
        assert!(value.get("output_ref").is_none());
        assert!(
            serde_json::from_value::<TaskRecord>(value)
                .unwrap()
                .output_ref
                .is_none()
        );
    }

    #[test_case(false; "legacy_agent")]
    #[test_case(true; "shell_without_agent_history")]
    fn job_record_migration_preserves_kind_and_owner(shell: bool) {
        let mut task = record();
        if shell {
            task.payload = JobPayload::Shell(ShellJobMetadata {
                call_id: TASK.into(),
                root_call_id: TASK.into(),
                command: TASK.into(),
                workdir: CWD.into(),
                timeout_ms: 120_000,
                mode: "build".into(),
                eta: None,
            });
            task.owner = JobOwner::Child {
                invocation_id: CHILD.into(),
            };
            task.spec = Value::Null;
        }
        let mut value = serde_json::to_value(&task).unwrap();
        if !shell {
            value.as_object_mut().unwrap().remove("payload");
            value.as_object_mut().unwrap().remove("owner");
        } else {
            assert!(value.get("spec").is_none());
        }
        let restored: TaskRecord = serde_json::from_value(value).unwrap();
        assert_eq!(
            restored.kind(),
            if shell {
                JobKind::Shell
            } else {
                JobKind::Agent
            }
        );
        assert_eq!(restored.owner, task.owner);
        assert_eq!(restored.events[0].event_id, EVENT);
    }

    #[test_case(false; "rollback_does_not_accept")]
    #[test_case(true; "commit_accepts_exact_owner_only")]
    fn owner_receipts_share_history_transaction(commit: bool) {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let mut task = record();
        task.owner = JobOwner::Child {
            invocation_id: CHILD.into(),
        };
        let database = SessionDatabase::open(&dir).unwrap();
        database.save_background_task(session.id, &task).unwrap();
        let message = json!({"task_event": {"invocation_id": INVOCATION, "task_id": TASK, "event_id": EVENT}});
        for owner in [
            JobOwner::Main,
            JobOwner::Child {
                invocation_id: OTHER_CHILD.into(),
            },
        ] {
            let transaction = database.connection().unchecked_transaction().unwrap();
            assert!(accept_owned_job_event(&transaction, session.id, &owner, &message).is_err());
            transaction.commit().unwrap();
            assert!(
                !database
                    .background_event_accepted(session.id, EVENT)
                    .unwrap()
            );
        }
        let transaction = database.connection().unchecked_transaction().unwrap();
        accept_owned_job_event(&transaction, session.id, &task.owner, &message).unwrap();
        if commit {
            transaction.commit().unwrap();
        } else {
            transaction.rollback().unwrap();
        }
        assert_eq!(
            database
                .background_event_accepted(session.id, EVENT)
                .unwrap(),
            commit
        );
    }

    #[test]
    fn continuation_preserves_only_previously_accepted_child_events() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let database = SessionDatabase::open(&dir).unwrap();
        let mut task = record();
        task.owner = JobOwner::Child {
            invocation_id: CHILD.into(),
        };
        database.save_background_task(session.id, &task).unwrap();
        let message = json!({"task_event": {"invocation_id": INVOCATION, "task_id": TASK, "event_id": EVENT}});
        assert!(
            database
                .checkpoint_job_owner(session.id, OTHER_CHILD, TASK, from_ref(&message))
                .is_err()
        );
        database
            .checkpoint_job_owner(session.id, CHILD, TASK, from_ref(&message))
            .unwrap();
        database
            .checkpoint_job_owner(session.id, OTHER_CHILD, TASK, from_ref(&message))
            .unwrap();
        let mut forged = message.clone();
        forged["task_event"]["task_id"] = json!(OTHER_CHILD);
        assert!(
            database
                .checkpoint_job_owner(session.id, OTHER_CHILD, TASK, &[forged])
                .is_err()
        );
        let transaction = database.connection().unchecked_transaction().unwrap();
        assert!(
            accept_owned_job_event(&transaction, session.id, &JobOwner::Main, &message).is_err()
        );
    }

    #[test]
    fn owner_checkpoints_reserve_task_identities_without_agent_streams() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let database = SessionDatabase::open(&dir).unwrap();
        assert!(!database.task_identity_exists(session.id, TASK).unwrap());
        database
            .checkpoint_job_owner::<Value>(session.id, CHILD, TASK, &[])
            .unwrap();
        assert!(database.task_identity_exists(session.id, TASK).unwrap());
        assert!(
            !database
                .task_identity_exists(SessionId::generate(), TASK)
                .unwrap()
        );
    }

    #[test_case(false; "hot")]
    #[test_case(true; "archived")]
    fn task_outcome_reference_is_retained_accounted_and_session_scoped(archived: bool) {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let store = ToolOutputStore::new(dir.clone());
        let reference = store.put(session.id, TASK).unwrap();
        let orphan = store.put(session.id, INVOCATION).unwrap();
        let mut task = record();
        task.output_ref = Some(reference.clone());
        let db = SessionDatabase::open(&dir).unwrap();
        db.save_background_task(session.id, &task).unwrap();
        if archived {
            task.events[0].suppressed = true;
            db.save_background_task(session.id, &task).unwrap();
            assert!(
                db.archive_background_task_runtime(
                    session.id,
                    &task,
                    &RuntimeRetry::new(None, &|| false)
                )
                .unwrap()
            );
        }
        db.connection()
            .execute("UPDATE saved_tool_outputs SET created_at = 0", [])
            .unwrap();
        assert_eq!(
            db.prune_unreferenced_outputs(UNREFERENCED_OUTPUT_GRACE, false)
                .unwrap(),
            1
        );
        assert_eq!(
            store.load_text(session.id, reference.id.clone()).unwrap(),
            TASK
        );
        assert!(store.load_text(session.id, orphan.id).is_err());
        assert!(
            store
                .load_text(SessionId::generate(), reference.id.clone())
                .is_err()
        );
        assert_eq!(
            db.stats().unwrap().saved_output_bytes,
            reference.byte_count as u64
        );
        assert_eq!(
            db.stats().unwrap().background_bytes,
            serde_json::to_vec(&task).unwrap().len() as u64
        );
        assert_eq!(
            db.background_tasks(session.id).unwrap()[0].output_ref,
            Some(reference)
        );
    }

    #[test_case(false; "background_record")]
    #[test_case(true; "historical_stream")]
    fn task_identity_lookup_retains_completed_ids_after_reopen(stream: bool) {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        {
            let db = SessionDatabase::open(&dir).unwrap();
            assert!(!db.task_identity_exists(session.id, TASK).unwrap());
            if stream {
                db.connection()
                    .execute(
                        "INSERT INTO subagent_streams(session_id, subagent_id) VALUES (?1, ?2)",
                        params![session.id.as_bytes().as_slice(), TASK],
                    )
                    .unwrap();
            } else {
                db.save_background_task(session.id, &record()).unwrap();
            }
        }
        let db = SessionDatabase::open(&dir).unwrap();
        assert!(db.task_identity_exists(session.id, TASK).unwrap());
        assert!(
            !db.task_identity_exists(SessionId::generate(), TASK)
                .unwrap()
        );
        assert!(!db.task_identity_exists(session.id, INVOCATION).unwrap());
    }

    #[test]
    fn task_rows_are_accounted_isolated_and_deleted_with_the_session() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let mut db = SessionDatabase::open(&dir).unwrap();
        db.save_background_task(session.id, &record()).unwrap();
        assert_eq!(db.background_tasks(session.id).unwrap().len(), 1);
        assert!(
            db.background_tasks(SessionId::generate())
                .unwrap()
                .is_empty()
        );
        let stats = db.stats().unwrap();
        assert_eq!(stats.background_invocation_count, 1);
        assert_eq!(
            stats.background_bytes,
            serde_json::to_vec(&record()).unwrap().len() as u64
        );
        session.push_message(TestMessage {
            task_event: json!({"task_id":TASK,"invocation_id":INVOCATION,"event_id":EVENT}),
        });
        session.save(&dir).unwrap();
        assert!(db.background_event_accepted(session.id, EVENT).unwrap());
        let event_ids = [EVENT.to_owned(), INVOCATION.to_owned()];
        let accepted = db
            .background_accepted_events(session.id, &event_ids)
            .unwrap();
        assert_eq!(accepted.len(), 1);
        assert!(accepted.contains(EVENT));
        assert!(
            db.background_accepted_events(SessionId::generate(), &event_ids)
                .unwrap()
                .is_empty()
        );
        session.replace_messages(Vec::new());
        session.save(&dir).unwrap();
        assert!(db.background_event_accepted(session.id, EVENT).unwrap());
        db.delete(session.id, session.persisted_write_version())
            .unwrap();
        assert!(db.background_tasks(session.id).unwrap().is_empty());
        assert!(!db.background_event_accepted(session.id, EVENT).unwrap());
    }

    #[test_case(false; "hot")]
    #[test_case(true; "archived")]
    fn a_forks_task_rows_are_its_own_accounted_and_deleted_with_it(archived: bool) {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut source = TestSession::new(MODEL, CWD);
        source.save(&dir).unwrap();
        let store = ToolOutputStore::new(dir.clone());
        let reference = store.put(source.id, TASK).unwrap();
        let mut task = record();
        task.output_ref = Some(reference.clone());
        let mut db = SessionDatabase::open(&dir).unwrap();
        let retry = RuntimeRetry::new(None, &|| false);
        let transcript = TranscriptWrite::Save(StoredTranscript::new(LEGACY_HISTORY).unwrap());
        db.save_background_task_runtime(source.id, &task, &transcript, &retry)
            .unwrap();
        source.push_message(TestMessage {
            task_event: json!({"task_id":TASK,"invocation_id":INVOCATION,"event_id":EVENT}),
        });
        source.save(&dir).unwrap();
        if archived {
            task.events[0].suppressed = true;
            db.save_background_task(source.id, &task).unwrap();
            assert!(
                db.archive_background_task_runtime(source.id, &task, &retry)
                    .unwrap()
            );
        }
        let mut fork = TestSession::new(MODEL, CWD);
        fork.copy_background_tasks_from(source.id, vec![task]);
        fork.save(&dir).unwrap();
        let task_bytes = |session: SessionId| -> i64 {
            db.connection()
                .query_row(
                    &format!(
                        "SELECT {} FROM sessions WHERE id = ?1",
                        super::SESSION_BYTES
                    ),
                    params![session.as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .unwrap()
        };

        assert_eq!(task_bytes(fork.id), task_bytes(source.id));
        assert_eq!(
            db.background_transcript(fork.id, INVOCATION)
                .unwrap()
                .as_deref(),
            Some(LEGACY_HISTORY)
        );
        assert!(db.background_event_accepted(fork.id, EVENT).unwrap());
        assert_eq!(
            store.load_text(fork.id, reference.id.clone()).unwrap(),
            TASK
        );
        let archive = db.background_history(fork.id, None, 1, None, None).unwrap();
        assert_eq!(archive.records.len(), usize::from(archived));
        db.delete(fork.id, fork.persisted_write_version()).unwrap();
        assert!(db.background_tasks(fork.id).unwrap().is_empty());
        assert_eq!(db.background_transcript(fork.id, INVOCATION).unwrap(), None);
        assert!(!db.background_event_accepted(fork.id, EVENT).unwrap());
        assert_eq!(db.background_tasks(source.id).unwrap().len(), 1);
        assert!(
            db.background_transcript(source.id, INVOCATION)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_fork_of_a_task_run_its_source_lacks_is_never_stored() {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut source = TestSession::new(MODEL, CWD);
        source.save(&dir).unwrap();
        let mut fork = TestSession::new(MODEL, CWD);
        fork.copy_background_tasks_from(source.id, vec![record()]);

        assert!(fork.save(&dir).is_err());
        assert!(TestSession::load(fork.id, &dir).is_err());
    }

    #[test_case("running", true, false; "active")]
    #[test_case("succeeded", false, false; "undelivered")]
    #[test_case("succeeded", true, true; "delivered")]
    fn trim_protects_active_and_undelivered_tasks(state: &str, accepted: bool, can_trim: bool) {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let mut db = SessionDatabase::open(&dir).unwrap();
        let mut record = record();
        record.state = state.into();
        record.events[0].accepted = accepted;
        db.save_background_task(session.id, &record).unwrap();
        let lease = SessionLease::acquire(&dir, session.id).unwrap();
        let trimmed = db.trim(&lease);
        if can_trim {
            assert!(trimmed.is_ok());
        } else {
            assert!(
                matches!(trimmed, Err(SessionError::BackgroundTasksPending { id }) if id == session.id)
            );
        }
        assert_eq!(db.background_tasks(session.id).unwrap().len(), 1);
    }
}
