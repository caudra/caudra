//! A project's memory notes as an append-only journal, with a binary tree of
//! one-line summaries built over it in the background.
//!
//! The notes stay Markdown files on disk; the journal records every version
//! each of them had. A scope is one project's journal. Its entries are
//! numbered 0, 1, 2, ... without gaps, so a summary node is named by its level
//! and index alone: node `(level, index)` covers the entries from
//! `index << level` up to, not including, `(index + 1) << level`.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use rusqlite::{
    Connection, OptionalExtension, Params, Row, Transaction, TransactionBehavior, params,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::fault::{self, Fault};
use crate::memory_collections::{Collection, SCOPE_SEPARATOR};
use crate::memory_sync::{Erasing, Erasure, Intent};
use crate::project_registry::ProjectRegistry;
use crate::sessions::{RuntimeRetry, SessionDatabase, SessionError};
use crate::spaces::Spaces;
use crate::{StateClass, StateDir};
use crate::{memory_index, memory_sync};

pub mod activity;

/// The journal's table. The body comes last so every other column of a row
/// sits ahead of its overflow pages.
macro_rules! entries_table {
    () => {
        r#"
CREATE TABLE memory_entries (
    scope      TEXT NOT NULL,
    seq        INTEGER NOT NULL CHECK(seq >= 0),
    kind       TEXT NOT NULL CHECK(kind IN ('note', 'delete')),
    name       TEXT NOT NULL,
    heading    TEXT NOT NULL,
    hash       BLOB CHECK(hash IS NULL OR length(hash) = 32),
    origin     TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    forgotten  INTEGER NOT NULL DEFAULT 0 CHECK(forgotten IN (0, 1)),
    model      TEXT,
    evidence   TEXT CHECK(evidence IS NULL OR json_valid(evidence)),
    body       TEXT NOT NULL,
    UNIQUE(scope, seq)
) STRICT;
CREATE INDEX memory_entries_name ON memory_entries(scope, name, seq);
"#
    };
}

/// [`entries_table`] as schema 23 made it, before the writer's model and
/// evidence.
macro_rules! entries_table_v23 {
    () => {
        r#"
CREATE TABLE memory_entries (
    scope      TEXT NOT NULL,
    seq        INTEGER NOT NULL CHECK(seq >= 0),
    kind       TEXT NOT NULL CHECK(kind IN ('note', 'delete')),
    name       TEXT NOT NULL,
    heading    TEXT NOT NULL,
    hash       BLOB CHECK(hash IS NULL OR length(hash) = 32),
    origin     TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    forgotten  INTEGER NOT NULL DEFAULT 0 CHECK(forgotten IN (0, 1)),
    body       TEXT NOT NULL,
    UNIQUE(scope, seq)
) STRICT;
CREATE INDEX memory_entries_name ON memory_entries(scope, name, seq);
"#
    };
}
#[cfg(test)]
pub(crate) use entries_table_v23;

macro_rules! nodes_table {
    () => {
        r#"
CREATE TABLE memory_nodes (
    scope            TEXT NOT NULL,
    level            INTEGER NOT NULL CHECK(level >= 0),
    idx              INTEGER NOT NULL CHECK(idx >= 0),
    text             TEXT,
    model            TEXT,
    created_ms       INTEGER NOT NULL,
    lease_owner      TEXT,
    lease_expires_ms INTEGER,
    PRIMARY KEY(scope, level, idx)
) STRICT, WITHOUT ROWID;
"#
    };
}

/// How often each note was recalled and read, and when it was last read and
/// last confirmed still true. Kept apart from the journal, so a count or a
/// confirmation never adds an entry.
macro_rules! access_table {
    () => {
        r#"
CREATE TABLE memory_access (
    scope            TEXT NOT NULL,
    name             TEXT NOT NULL,
    recalled         INTEGER NOT NULL DEFAULT 0 CHECK(recalled >= 0),
    read             INTEGER NOT NULL DEFAULT 0 CHECK(read >= 0),
    last_read_ms     INTEGER,
    last_verified_ms INTEGER,
    PRIMARY KEY(scope, name)
) STRICT, WITHOUT ROWID;
"#
    };
}

pub const MAX_ENTRY_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_NODE_TEXT_BYTES: usize = 4 * 1024;
pub const MAX_HEADING_BYTES: usize = 120;
const NOTE_KIND: &str = "note";
const DELETE_KIND: &str = "delete";
const SESSION_ORIGIN_PREFIX: &str = "session:";
const EXTERNAL_ORIGIN: &str = "external";
const IMPORT_ORIGIN: &str = "import";
const LEARNER_ORIGIN_PREFIX: &str = "learner:";
const DREAM_ORIGIN_PREFIX: &str = "dream:";
const REVERT_ORIGIN_PREFIX: &str = "revert:";
const SYNCED_ORIGIN: &str = "synced";
const FRONTMATTER_FENCE: &str = "---";
const HEADING_MARKER: char = '#';
const KIND_FIELD: &str = "entry kind";
const ORIGIN_FIELD: &str = "entry origin";
const SEQ_FIELD: &str = "sequence number";
const COUNT_FIELD: &str = "note count";
const INDEX_FIELD: &str = "node index";
const BODY_BYTES_FIELD: &str = "body size";
const EVIDENCE_FIELD: &str = "note evidence";
const COUNT_FIELD_RECALLED: &str = "recall count";
const COUNT_FIELD_READ: &str = "read count";
/// How many sessions' reads of one note are remembered, so each counts once.
pub const MAX_READERS: i64 = 256;
/// Every [`EntryMeta`] column, in the order [`entry_meta`] reads them. The
/// body is the table's last column and `octet_length` takes its size from the
/// record header, so listing entries never loads a body.
const META_COLUMNS: &str = "seq, kind, name, heading, octet_length(body), origin, created_ms, \
    forgotten, model, evidence";
/// The column [`entry`] reads the body from, right after [`META_COLUMNS`].
const BODY_COLUMN: usize = 10;
/// Holds for the row that is its name's live note: the newest entry of that
/// name, a note, and not forgotten.
pub(crate) const LIVE: &str = "kind = 'note' AND forgotten = 0 AND seq = (SELECT max(newer.seq) \
    FROM memory_entries newer WHERE newer.scope = memory_entries.scope \
    AND newer.name = memory_entries.name)";
const NEXT_SEQ: &str = "SELECT coalesce(max(seq) + 1, 0) FROM memory_entries WHERE scope = ?1";
const APPEND_OPERATION: &str = "memory journal append";
const RECONCILE_OPERATION: &str = "memory journal reconcile";
const FORGET_OPERATION: &str = "memory journal forget";
const FORGET_INTENT_OPERATION: &str = "memory journal forget intent";
const PURGE_OPERATION: &str = "memory journal purge";
const CLAIM_OPERATION: &str = "memory node claim";
const STORE_NODE_OPERATION: &str = "memory node store";
const RELEASE_OPERATION: &str = "memory node release";
const UNBUILD_OPERATION: &str = "memory node unbuild";
const TRANSFER_OPERATION: &str = "memory journal transfer";
const ACCESS_OPERATION: &str = "memory access count";
const CONFIRM_OPERATION: &str = "memory note confirm";
/// What a note keeps beside its entries: kept when it goes, so undoing its
/// removal brings them back, and dropped when a note of its name starts
/// anew.
const CARRIED_TABLES: [&str; 3] = ["memory_access", "memory_cues", "memory_reads"];
/// Every row a note has outside its entries, which Forget and purge drop.
const NOTE_SIDE_TABLES: [&str; 8] = [
    "memory_access",
    "memory_sync_deleted",
    "memory_cues",
    "memory_reads",
    "memory_stable",
    "memory_pending",
    "memory_claims",
    "memory_dreamed",
];

/// Holds for a row of `table`, keyed by scope `?1` and name, whose note is
/// live: a side row a deleted note keeps for its undoing stays out of sight.
pub(crate) fn live_note(table: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM memory_entries WHERE memory_entries.scope = ?1 \
         AND memory_entries.name = {table}.name AND {LIVE})"
    )
}

/// The journal as a fresh database creates it.
pub(crate) const TABLES: &str = concat!(entries_table!(), nodes_table!(), access_table!());

/// The journal as schema 23 added it.
pub(crate) const TABLES_V23: &str = concat!(entries_table_v23!(), nodes_table!());

/// Part of schema 62: each entry keeps the model that wrote it and the history
/// it cites, ahead of the body, and the access counts get a table of their
/// own.
pub(crate) const PROVENANCE_MIGRATION: &str = concat!(
    "DROP INDEX memory_entries_name;\nALTER TABLE memory_entries RENAME TO memory_entries_v61;\n",
    entries_table!(),
    "INSERT INTO memory_entries \
     (scope, seq, kind, name, heading, hash, origin, created_ms, forgotten, body) \
     SELECT scope, seq, kind, name, heading, hash, origin, created_ms, forgotten, body \
     FROM memory_entries_v61;\nDROP TABLE memory_entries_v61;\n",
    access_table!()
);

macro_rules! watermark_columns {
    () => {
        "ALTER TABLE memory_nodes ADD COLUMN through_seq INTEGER;\n"
    };
}

/// Part of schema 62: how many entries of its scope the journal held when
/// each summary line's material was read.
pub(crate) const WATERMARKS: &str = watermark_columns!();

/// [`WATERMARKS`] for a database written before them: a built line is taken
/// to know every entry written by the time it was, the one time a clock
/// stands in for the journal's order.
pub(crate) const WATERMARKS_MIGRATION: &str = concat!(
    watermark_columns!(),
    "UPDATE memory_nodes SET through_seq = max((idx + 1) << level, (SELECT coalesce(max(seq) + 1, 0) \
     FROM memory_entries WHERE memory_entries.scope = memory_nodes.scope \
     AND memory_entries.created_ms <= memory_nodes.created_ms)) WHERE text IS NOT NULL;\n"
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Note,
    Delete,
}

impl EntryKind {
    pub(crate) const fn storage_name(self) -> &'static str {
        match self {
            Self::Note => NOTE_KIND,
            Self::Delete => DELETE_KIND,
        }
    }

    fn from_storage_name(value: &str) -> Option<Self> {
        match value {
            NOTE_KIND => Some(Self::Note),
            DELETE_KIND => Some(Self::Delete),
            _ => None,
        }
    }
}

/// Who made a change: a session, an edit to the file made outside Caudra, an
/// import, a continual-learning or dreaming run, the undoing of a run's
/// changes, by the run's id, or another machine, through the hub sync.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntryOrigin {
    Session(String),
    External,
    Import,
    Learner(i64),
    Dream(i64),
    Revert(i64),
    Synced,
}

impl EntryOrigin {
    pub(crate) fn storage_name(&self) -> String {
        match self {
            Self::Session(id) => format!("{SESSION_ORIGIN_PREFIX}{id}"),
            Self::External => EXTERNAL_ORIGIN.to_owned(),
            Self::Import => IMPORT_ORIGIN.to_owned(),
            Self::Learner(run) => format!("{LEARNER_ORIGIN_PREFIX}{run}"),
            Self::Dream(run) => format!("{DREAM_ORIGIN_PREFIX}{run}"),
            Self::Revert(run) => format!("{REVERT_ORIGIN_PREFIX}{run}"),
            Self::Synced => SYNCED_ORIGIN.to_owned(),
        }
    }

    fn from_storage_name(value: &str) -> Option<Self> {
        if let Some(run) = value.strip_prefix(LEARNER_ORIGIN_PREFIX) {
            return run.parse().ok().map(Self::Learner);
        }
        if let Some(run) = value.strip_prefix(DREAM_ORIGIN_PREFIX) {
            return run.parse().ok().map(Self::Dream);
        }
        if let Some(run) = value.strip_prefix(REVERT_ORIGIN_PREFIX) {
            return run.parse().ok().map(Self::Revert);
        }
        match value {
            EXTERNAL_ORIGIN => Some(Self::External),
            IMPORT_ORIGIN => Some(Self::Import),
            SYNCED_ORIGIN => Some(Self::Synced),
            _ => value
                .strip_prefix(SESSION_ORIGIN_PREFIX)
                .map(|id| Self::Session(id.to_owned())),
        }
    }
}

/// What a version of a note rests on: the model that wrote it and the
/// history references it cites. Empty for an edit made outside Caudra and
/// for an import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provenance {
    pub model: Option<String>,
    pub evidence: Vec<String>,
}

/// How a note has been used since it got its name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    /// Recall reminders that named it.
    pub recalled: u64,
    /// Sessions that read it whole.
    pub read: u64,
    pub last_read_ms: Option<i64>,
    /// When it was last confirmed still true, apart from any change to it.
    pub last_verified_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryMeta {
    pub seq: u64,
    pub kind: EntryKind,
    pub name: String,
    pub heading: String,
    pub body_bytes: u64,
    pub origin: EntryOrigin,
    pub created_ms: i64,
    pub forgotten: bool,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub meta: EntryMeta,
    pub body: String,
}

/// A summary node. One without text is only a lease: an owner is building it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredNode {
    pub level: u32,
    pub index: u64,
    pub text: Option<String>,
    pub model: Option<String>,
    pub created_ms: i64,
    pub lease_owner: Option<String>,
    pub lease_expires_ms: Option<i64>,
    /// Of a built node, how many entries of the scope its writer knew of:
    /// an entry replaced by one at or past this seq was replaced after it.
    pub through: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalChange {
    Note {
        name: String,
        body: String,
        created_ms: i64,
        provenance: Provenance,
    },
    Delete {
        name: String,
        created_ms: i64,
    },
}

impl JournalChange {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Note { name, .. } | Self::Delete { name, .. } => name,
        }
    }

    fn created_ms(&self) -> i64 {
        match self {
            Self::Note { created_ms, .. } | Self::Delete { created_ms, .. } => *created_ms,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), MemoryJournalError> {
        match self {
            Self::Note { name, body, .. } if body.len() > MAX_ENTRY_BODY_BYTES => {
                Err(MemoryJournalError::TooLarge {
                    name: name.clone(),
                    bytes: body.len(),
                })
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ForgetReport {
    pub entries: usize,
    pub nodes: usize,
}

impl ForgetReport {
    fn add(&mut self, other: Self) {
        self.entries += other.entries;
        self.nodes += other.nodes;
    }
}

/// What [`MemoryJournal::forget_as`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forgot {
    /// The note was erased; `version` is the hub version the erasure took.
    Erased {
        report: ForgetReport,
        version: Option<u64>,
    },
    /// Only the sync recorded the Forget: the note here is not the one it
    /// erased.
    Recorded,
    /// The sync may not apply this Forget now.
    Refused,
}

#[derive(Debug, thiserror::Error)]
pub enum MemoryJournalError {
    #[error("memory journal storage operation failed: {0}")]
    Session(#[from] SessionError),
    #[error("memory journal database operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("memory note change failed: {0}")]
    Io(#[from] io::Error),
    #[error("memory note {name} is {bytes} bytes, maximum is {maximum}", maximum = MAX_ENTRY_BODY_BYTES)]
    TooLarge { name: String, bytes: usize },
    #[error(
        "memory summary at level {level}, index {index} is {bytes} bytes, maximum is {maximum}",
        maximum = MAX_NODE_TEXT_BYTES
    )]
    NodeTooLarge {
        level: u32,
        index: u64,
        bytes: usize,
    },
    #[error("invalid memory journal {field}: {value}")]
    Invalid { field: &'static str, value: String },
    #[error("memory note changed since it was read")]
    StaleNote,
    #[error("reviewed memory audience changed")]
    StaleAudience,
    #[error("memory collection {0} is being deleted")]
    Deleting(String),
    #[error("memory collection {0} is gone")]
    Gone(String),
    #[error("memory note {name} already exists in {scope}")]
    Taken { scope: String, name: String },
}

pub fn body_hash(body: &str) -> [u8; 32] {
    Sha256::digest(body.as_bytes()).into()
}

/// The line a note is known by: its first line with text past any YAML
/// frontmatter, without heading markers, cut to [`MAX_HEADING_BYTES`]. A fence
/// that never closes is not frontmatter, or it would swallow the whole note.
pub fn heading(body: &str) -> String {
    let mut lines = body.lines().map(str::trim);
    let mut text_lines = lines.clone();
    if lines.find(|line| !line.is_empty()) == Some(FRONTMATTER_FENCE)
        && lines.any(|line| line == FRONTMATTER_FENCE)
    {
        text_lines = lines;
    }
    let text = text_lines
        .map(|line| line.trim_start_matches(HEADING_MARKER).trim_start())
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    text[..text.floor_char_boundary(MAX_HEADING_BYTES)].to_owned()
}

/// Every scope's journal and summary tree. They live in the persistent root,
/// beside the notes they record.
pub struct MemoryJournal {
    database: SessionDatabase,
    pub(crate) state_root: PathBuf,
}

impl MemoryJournal {
    pub fn open_read_only(state_dir: &StateDir) -> Result<Self, MemoryJournalError> {
        Ok(Self {
            database: SessionDatabase::open_read_only(
                &state_dir.for_class(StateClass::Persistent),
            )?,
            state_root: state_dir.persistent_path().to_owned(),
        })
    }

    pub fn open(state_dir: &StateDir) -> Result<Self, MemoryJournalError> {
        Ok(Self {
            database: SessionDatabase::open_state(&state_dir.for_class(StateClass::Persistent))?,
            state_root: state_dir.persistent_path().to_owned(),
        })
    }

    /// How many entries the scope ever had: one past its newest number.
    pub fn len(&self, scope: &str) -> Result<u64, MemoryJournalError> {
        self.connection()
            .query_row_and_then(NEXT_SEQ, [scope], |row| row_u64(row, 0, SEQ_FIELD))
    }

    /// Entries numbered `from_seq` on, oldest first, without their bodies.
    pub fn entries(
        &self,
        scope: &str,
        from_seq: u64,
    ) -> Result<Vec<EntryMeta>, MemoryJournalError> {
        self.query_rows(
            &format!(
                "SELECT {META_COLUMNS} FROM memory_entries WHERE scope = ?1 AND seq >= ?2 \
                 ORDER BY seq"
            ),
            params![scope, sql_integer(from_seq, SEQ_FIELD)?],
            entry_meta,
        )
    }

    pub fn entry(&self, scope: &str, seq: u64) -> Result<Option<Entry>, MemoryJournalError> {
        Ok(self.bodies(scope, &[seq])?.pop())
    }

    /// The entries `seqs` names, oldest first. A number naming no entry is
    /// skipped.
    pub fn bodies(&self, scope: &str, seqs: &[u64]) -> Result<Vec<Entry>, MemoryJournalError> {
        self.query_rows(
            &format!(
                "SELECT {META_COLUMNS}, body FROM memory_entries WHERE scope = ?1 \
                 AND seq IN (SELECT value FROM json_each(?2)) ORDER BY seq"
            ),
            params![scope, Value::from(seqs.to_vec()).to_string()],
            entry,
        )
    }

    /// Every live note: per name, its newest entry when that is a note nobody
    /// forgot. Oldest first.
    pub fn current(&self, scope: &str) -> Result<Vec<Entry>, MemoryJournalError> {
        self.query_rows(
            &format!(
                "SELECT {META_COLUMNS}, body FROM memory_entries WHERE scope = ?1 AND {LIVE} \
                 ORDER BY seq"
            ),
            [scope],
            entry,
        )
    }

    /// The live rows, without loading their journaled bodies.
    pub fn current_metadata(&self, scope: &str) -> Result<Vec<EntryMeta>, MemoryJournalError> {
        self.query_rows(
            &format!(
                "SELECT {META_COLUMNS} FROM memory_entries WHERE scope = ?1 AND {LIVE} ORDER BY seq"
            ),
            [scope],
            entry_meta,
        )
    }

    pub fn has_live_note(&self, scope: &str, name: &str) -> Result<bool, MemoryJournalError> {
        Ok(self.connection().query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM memory_entries WHERE scope=?1 AND name=?2 AND {LIVE})"
            ),
            params![scope, name],
            |row| row.get(0),
        )?)
    }

    /// How many live notes the scope has, without reading them.
    pub fn live_count(&self, scope: &str) -> Result<u64, MemoryJournalError> {
        self.connection().query_row_and_then(
            &format!("SELECT count(*) FROM memory_entries WHERE scope = ?1 AND {LIVE}"),
            [scope],
            |row| row_u64(row, 0, COUNT_FIELD),
        )
    }

    /// The live note named `name`, if there is one.
    pub fn live(&self, scope: &str, name: &str) -> Result<Option<Entry>, MemoryJournalError> {
        Ok(self
            .query_rows::<_, Vec<_>>(
                &format!(
                    "SELECT {META_COLUMNS}, body FROM memory_entries \
                     WHERE scope = ?1 AND name = ?2 AND {LIVE}"
                ),
                params![scope, name],
                entry,
            )?
            .pop())
    }

    /// Runs `read` in one read transaction, so a caller combining several
    /// queries sees the journal and the tree as they stood at one moment.
    pub fn read<T>(
        &self,
        read: impl FnOnce(&Self) -> Result<T, MemoryJournalError>,
    ) -> Result<T, MemoryJournalError> {
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Deferred)?;
        let value = read(self)?;
        transaction.commit()?;
        Ok(value)
    }

    pub fn current_hashes(
        &self,
        scope: &str,
    ) -> Result<HashMap<String, [u8; 32]>, MemoryJournalError> {
        self.query_rows(
            &format!("SELECT name, hash FROM memory_entries WHERE scope = ?1 AND {LIVE}"),
            [scope],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Every live note's newest entry number and hash, by name.
    pub fn live_stamps(
        &self,
        scope: &str,
    ) -> Result<HashMap<String, (u64, [u8; 32])>, MemoryJournalError> {
        self.query_rows(
            &format!("SELECT name, seq, hash FROM memory_entries WHERE scope = ?1 AND {LIVE}"),
            [scope],
            |row| Ok((row.get(0)?, (row_u64(row, 1, SEQ_FIELD)?, row.get(2)?))),
        )
    }

    /// Every node row, built or only leased, by level then index.
    pub fn nodes(&self, scope: &str) -> Result<Vec<StoredNode>, MemoryJournalError> {
        self.query_rows(
            "SELECT level, idx, text, model, created_ms, lease_owner, lease_expires_ms, \
             through_seq FROM memory_nodes WHERE scope = ?1 ORDER BY level, idx",
            [scope],
            |row| {
                let through: Option<i64> = row.get(7)?;
                Ok(StoredNode {
                    level: row.get(0)?,
                    index: row_u64(row, 1, INDEX_FIELD)?,
                    text: row.get(2)?,
                    model: row.get(3)?,
                    created_ms: row.get(4)?,
                    lease_owner: row.get(5)?,
                    lease_expires_ms: row.get(6)?,
                    through: through.and_then(|through| u64::try_from(through).ok()),
                })
            },
        )
    }

    /// Runs `effect`, which writes or deletes the note's file, while holding
    /// the journal's write lock, so racing processes leave the files and the
    /// journal in the same order. Then records `change` and returns its number,
    /// unless it changes nothing: a note whose live version has the same body,
    /// or a delete of a name with no live note.
    pub fn append(
        &self,
        scope: &str,
        change: JournalChange,
        origin: &EntryOrigin,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Option<u64>, MemoryJournalError> {
        change.validate()?;
        let transaction = self.begin_write(APPEND_OPERATION)?;
        writable(&transaction, scope)?;
        effect()?;
        let seq = record_deliberate(&transaction, scope, &change, origin)?;
        transaction.commit()?;
        Ok(seq)
    }

    /// Moves a note from scope `from` to scope `to`: runs `effect`, which
    /// writes the file in `to` and removes it from `from`, while holding the
    /// write lock, then records `note` in `to` and its delete in `from` in the
    /// same transaction, and moves the note's access counts along. The move
    /// is kept as lineage, so a Forget reaches the note's history in `from`.
    /// Returns both numbers, or `None` when `from` holds no live note of
    /// that name. Refused when `to` already holds one.
    pub fn transfer(
        &self,
        from: &str,
        to: &str,
        expected: Option<u64>,
        note: JournalChange,
        origin: &EntryOrigin,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Option<[u64; 2]>, MemoryJournalError> {
        self.transfer_if([from, to], expected, note, origin, |_| true, effect)
    }

    /// Validate the operator's reviewed audience after obtaining the writer lock,
    /// on the same connection as the transfer, before touching either file.
    pub fn transfer_if(
        &self,
        [from, to]: [&str; 2],
        expected: Option<u64>,
        note: JournalChange,
        origin: &EntryOrigin,
        reviewed: impl FnOnce(&Self) -> bool,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Option<[u64; 2]>, MemoryJournalError> {
        let JournalChange::Note {
            name, created_ms, ..
        } = &note
        else {
            return Err(MemoryJournalError::Invalid {
                field: KIND_FIELD,
                value: DELETE_KIND.to_owned(),
            });
        };
        note.validate()?;
        let transaction = self.begin_write(TRANSFER_OPERATION)?;
        if !reviewed(self) {
            return Err(MemoryJournalError::StaleAudience);
        }
        writable(&transaction, from)?;
        writable(&transaction, to)?;
        let live = transaction
            .query_row(
                &format!(
                    "SELECT seq FROM memory_entries WHERE scope = ?1 AND name = ?2 AND {LIVE}"
                ),
                params![from, name],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        if expected.is_some()
            && live
                != expected
                    .map(|seq| sql_integer(seq, SEQ_FIELD))
                    .transpose()?
        {
            return Err(MemoryJournalError::StaleNote);
        }
        if live.is_none() {
            return Ok(None);
        }
        if holds_live(&transaction, to, name)? {
            return Err(MemoryJournalError::Taken {
                scope: to.to_owned(),
                name: name.clone(),
            });
        }
        effect()?;
        let delete = JournalChange::Delete {
            name: name.clone(),
            created_ms: *created_ms,
        };
        let written = record(&transaction, to, &note, &origin.storage_name())?;
        let deleted = record_deliberate(&transaction, from, &delete, origin)?;
        let moved = written.zip(deleted);
        match moved {
            Some((written, deleted)) => record_transfer(
                &transaction,
                [from, to],
                name,
                [deleted, written],
                *created_ms,
            )?,
            None => carry(&transaction, from, to, name)?,
        }
        transaction.commit()?;
        Ok(moved.map(|(written, deleted)| [written, deleted]))
    }

    /// Records changes found on disk under the rules [`Self::append`] skips
    /// by, so the same changes reconciled again, through this journal or
    /// another, append nothing. `on_disk` tells, while the write lock is
    /// held, whether a change still stands on disk, so text that a Forget
    /// erased after it was read is never recorded; a change that no longer
    /// stands is left out.
    pub fn reconcile(
        &self,
        scope: &str,
        changes: &[JournalChange],
        origin: &EntryOrigin,
        mut on_disk: impl FnMut(&JournalChange) -> bool,
    ) -> Result<Vec<u64>, MemoryJournalError> {
        changes.iter().try_for_each(JournalChange::validate)?;
        let origin = origin.storage_name();
        let transaction = self.begin_write(RECONCILE_OPERATION)?;
        let mut appended = Vec::new();
        for change in changes.iter().filter(|change| on_disk(change)) {
            appended.extend(record(&transaction, scope, change, &origin)?);
        }
        transaction.commit()?;
        Ok(appended)
    }

    /// Leases node `(level, index)` to `owner` until `now_ms + lease_ms`. A
    /// node with no row is free; an unbuilt one is free once its lease expires,
    /// and its holder may renew it before then.
    pub fn claim(
        &self,
        scope: &str,
        level: u32,
        index: u64,
        owner: &str,
        now_ms: i64,
        lease_ms: i64,
    ) -> Result<bool, MemoryJournalError> {
        let claimed = self.write_one(
            CLAIM_OPERATION,
            "INSERT INTO memory_nodes (scope, level, idx, created_ms, lease_owner, lease_expires_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(scope, level, idx) DO UPDATE SET created_ms = excluded.created_ms, \
             lease_owner = excluded.lease_owner, lease_expires_ms = excluded.lease_expires_ms \
             WHERE text IS NULL AND (lease_owner = excluded.lease_owner \
             OR lease_expires_ms <= excluded.created_ms)",
            params![
                scope,
                level,
                sql_integer(index, INDEX_FIELD)?,
                now_ms,
                owner,
                now_ms.saturating_add(lease_ms)
            ],
        )?;
        Ok(claimed > 0)
    }

    /// Builds the node `owner` holds the lease on, expired or not, written
    /// knowing the scope's first `through` entries. False when the lease is
    /// gone: forgetting a note removed it, or another owner took it over.
    #[allow(clippy::too_many_arguments)]
    pub fn store_node(
        &self,
        scope: &str,
        level: u32,
        index: u64,
        owner: &str,
        text: &str,
        model: &str,
        now_ms: i64,
        through: u64,
    ) -> Result<bool, MemoryJournalError> {
        if text.len() > MAX_NODE_TEXT_BYTES {
            return Err(MemoryJournalError::NodeTooLarge {
                level,
                index,
                bytes: text.len(),
            });
        }
        let stored = self.write_one(
            STORE_NODE_OPERATION,
            "UPDATE memory_nodes SET text = ?5, model = ?6, created_ms = ?7, lease_owner = NULL, \
             lease_expires_ms = NULL, through_seq = ?8 \
             WHERE scope = ?1 AND level = ?2 AND idx = ?3 AND text IS NULL AND lease_owner = ?4",
            params![
                scope,
                level,
                sql_integer(index, INDEX_FIELD)?,
                owner,
                text,
                model,
                now_ms,
                sql_integer(through, SEQ_FIELD)?
            ],
        )?;
        Ok(stored > 0)
    }

    /// Gives up the lease `owner` holds on an unbuilt node.
    pub fn release(
        &self,
        scope: &str,
        level: u32,
        index: u64,
        owner: &str,
    ) -> Result<(), MemoryJournalError> {
        self.write_one(
            RELEASE_OPERATION,
            "DELETE FROM memory_nodes \
             WHERE scope = ?1 AND level = ?2 AND idx = ?3 AND text IS NULL AND lease_owner = ?4",
            params![scope, level, sql_integer(index, INDEX_FIELD)?, owner],
        )?;
        Ok(())
    }

    /// Drops the text of node `(level, index)`, as [`Self::forget`] drops the
    /// nodes that read a forgotten note, so the summarizer writes it again.
    /// Only the text written at `written_ms` goes, so a line rebuilt since
    /// stays. False when the node was rebuilt or dropped meanwhile.
    pub fn unbuild(
        &self,
        scope: &str,
        level: u32,
        index: u64,
        written_ms: i64,
    ) -> Result<bool, MemoryJournalError> {
        Ok(self.write_one(
            UNBUILD_OPERATION,
            "DELETE FROM memory_nodes WHERE scope = ?1 AND level = ?2 AND idx = ?3 \
             AND created_ms = ?4 AND text IS NOT NULL",
            params![scope, level, sql_integer(index, INDEX_FIELD)?, written_ms],
        )? > 0)
    }

    /// Runs `effect`, which deletes the note's file, while holding the write
    /// lock. Then blanks every entry of `name` and drops every node, built or
    /// leased, whose range ends after the name's first entry, because any
    /// summary written since could have read the note. A node ends after
    /// `first` exactly when `idx >= first >> level`, which, unlike
    /// `(idx + 1) << level`, cannot overflow. The learned edits of the note
    /// go too, so nothing can bring it back, with the conversation of every
    /// run that wrote it and of every dream that read its scope. A dream
    /// still running over the scope can then neither save its conversation
    /// nor change memory. The note's history goes the same way in every
    /// scope it was moved here from.
    pub fn forget(
        &self,
        scope: &str,
        name: &str,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<ForgetReport, MemoryJournalError> {
        match self.forget_as(scope, name, &Erasure::Local, effect)? {
            Forgot::Erased { report, .. } => Ok(report),
            Forgot::Recorded | Forgot::Refused => Ok(ForgetReport::default()),
        }
    }

    /// Scopes whose pending placement images must settle before Forget can
    /// blank either endpoint, including a historical endpoint in its lineage.
    pub fn pending_placement_scopes(
        &self,
        scope: &str,
        name: &str,
    ) -> Result<Vec<String>, MemoryJournalError> {
        self.query_rows(
            "WITH RECURSIVE lineage(scope,through) AS (
            SELECT ?1,9223372036854775807 UNION
            SELECT t.from_scope,t.from_seq FROM memory_transfers t JOIN lineage l
              ON l.scope=t.to_scope AND t.to_seq<=l.through WHERE t.name=?2)
            SELECT DISTINCT p.scope FROM memory_pending p JOIN memory_placement_moves m
              ON m.name=p.name AND p.scope IN (m.source,m.destination)
            WHERE p.name=?2 AND (m.source IN (SELECT scope FROM lineage) OR
              m.destination IN (SELECT scope FROM lineage))",
            params![scope, name],
            |r| Ok(r.get(0)?),
        )
    }

    /// [`Self::forget`] as `erasure` asks, which the sync uses for the
    /// Forgets another machine made. In a collection with sync state, the
    /// Forget's intent is committed first with the authority it comes under,
    /// so a Forget cut short is finished, by [`Self::finish_forget`], before
    /// the sync reads the folder again, and the sync's own rows change in
    /// the transaction that blanks the journal. A Forget another machine
    /// asked for without that authority does nothing.
    pub fn forget_as(
        &self,
        scope: &str,
        name: &str,
        erasure: &Erasure,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Forgot, MemoryJournalError> {
        let intent = match Collection::from_scope(scope) {
            Some(_) => {
                let transaction = self.begin_write(FORGET_INTENT_OPERATION)?;
                let intent = memory_sync::intend(&transaction, scope, name, erasure)?;
                transaction.commit()?;
                intent
            }
            None => None,
        };
        if intent.is_none() && *erasure != Erasure::Local {
            return Ok(Forgot::Refused);
        }
        fault::reached(Fault::ForgetIntended)?;
        self.erase(scope, name, intent.as_ref(), effect)
    }

    /// Runs Forget `intent` of `scope`, whose intent was committed and that
    /// was cut short, provided no one ran it since and the authority it was
    /// asked under still stands. `effect` deletes the note's file.
    pub fn finish_forget(
        &self,
        scope: &str,
        intent: &Intent,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Forgot, MemoryJournalError> {
        self.erase(scope, &intent.name, Some(intent), effect)
    }

    fn erase(
        &self,
        scope: &str,
        name: &str,
        intent: Option<&Intent>,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Forgot, MemoryJournalError> {
        let transaction = self.begin_write(FORGET_OPERATION)?;
        if let Some(intent) = intent
            && !memory_sync::claim(&transaction, intent)?
        {
            return Ok(Forgot::Refused);
        }
        let erasing = memory_sync::erasing(&transaction, scope, name, intent)?;
        if erasing != Erasing::Erase {
            memory_sync::erased(&transaction, scope, name, intent, erasing)?;
            transaction.commit()?;
            return Ok(match erasing {
                Erasing::Record => Forgot::Recorded,
                _ => Forgot::Refused,
            });
        }
        let mut report = blank(&transaction, scope, name, i64::MAX)?;
        drop_side_rows(&transaction, scope, name)?;
        report.add(erase_lineage(&transaction, scope, name)?);
        let version = memory_sync::erased(&transaction, scope, name, intent, erasing)?;
        effect()?;
        transaction.commit()?;
        Ok(Forgot::Erased { report, version })
    }

    /// Deletes the scope's whole journal and tree. Returns how many entries
    /// went.
    pub fn purge(&self, scope: &str) -> Result<u64, MemoryJournalError> {
        let transaction = self.begin_write(PURGE_OPERATION)?;
        let entries = purge_scope(&transaction, scope)?;
        transaction.commit()?;
        Ok(entries)
    }

    /// Counts one recall of each live note among `names`.
    pub fn count_recalls(&self, scope: &str, names: &[&str]) -> Result<(), MemoryJournalError> {
        self.write_one(
            ACCESS_OPERATION,
            &format!(
                "INSERT INTO memory_access (scope, name, recalled) \
                 SELECT ?1, value, 1 FROM json_each(?2) WHERE EXISTS \
                 (SELECT 1 FROM memory_entries WHERE scope = ?1 AND name = value AND {LIVE}) \
                 ON CONFLICT(scope, name) DO UPDATE SET recalled = recalled + 1"
            ),
            params![scope, Value::from(names.to_vec()).to_string()],
        )?;
        Ok(())
    }

    /// Counts session `session` reading the live note `name` at `now_ms`,
    /// once however often it rereads. False when no live note has that name
    /// or the session read it before. Each note remembers its latest
    /// [`MAX_READERS`] readers.
    pub fn count_read(
        &self,
        scope: &str,
        name: &str,
        session: &str,
        now_ms: i64,
    ) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(ACCESS_OPERATION)?;
        let first = transaction.execute(
            &format!(
                "INSERT INTO memory_reads (scope, name, session, read_ms) \
                 SELECT ?1, ?2, ?3, ?4 WHERE EXISTS \
                 (SELECT 1 FROM memory_entries WHERE scope = ?1 AND name = ?2 AND {LIVE}) \
                 ON CONFLICT(scope, name, session) DO NOTHING"
            ),
            params![scope, name, session, now_ms],
        )? > 0;
        if first {
            transaction.execute(
                "INSERT INTO memory_access (scope, name, read, last_read_ms) \
                 VALUES (?1, ?2, 1, ?3) ON CONFLICT(scope, name) DO UPDATE \
                 SET read = read + 1, last_read_ms = excluded.last_read_ms",
                params![scope, name, now_ms],
            )?;
            transaction.execute(
                "DELETE FROM memory_reads WHERE scope = ?1 AND name = ?2 AND session NOT IN \
                 (SELECT session FROM memory_reads WHERE scope = ?1 AND name = ?2 \
                 ORDER BY read_ms DESC, session LIMIT ?3)",
                params![scope, name, MAX_READERS],
            )?;
        }
        transaction.commit()?;
        Ok(first)
    }

    /// Records that the live note `name` still held at `now_ms`, without an
    /// entry, so the tree and the view stay as they are. False when no live
    /// note has that name.
    pub fn confirm(
        &self,
        scope: &str,
        name: &str,
        now_ms: i64,
    ) -> Result<bool, MemoryJournalError> {
        let confirmed = self.write_one(
            CONFIRM_OPERATION,
            &format!(
                "INSERT INTO memory_access (scope, name, last_verified_ms) \
                 SELECT ?1, ?2, ?3 WHERE EXISTS \
                 (SELECT 1 FROM memory_entries WHERE scope = ?1 AND name = ?2 AND {LIVE}) \
                 ON CONFLICT(scope, name) DO UPDATE SET last_verified_ms = excluded.last_verified_ms"
            ),
            params![scope, name, now_ms],
        )?;
        Ok(confirmed > 0)
    }

    /// The access counts of every live note that has any, by name.
    pub fn accesses(&self, scope: &str) -> Result<HashMap<String, Access>, MemoryJournalError> {
        self.query_rows(
            &format!(
                "SELECT name, recalled, read, last_read_ms, last_verified_ms FROM memory_access \
                 WHERE scope = ?1 AND {}",
                live_note("memory_access")
            ),
            [scope],
            |row| {
                Ok((
                    row.get(0)?,
                    Access {
                        recalled: row_u64(row, 1, COUNT_FIELD_RECALLED)?,
                        read: row_u64(row, 2, COUNT_FIELD_READ)?,
                        last_read_ms: row.get(3)?,
                        last_verified_ms: row.get(4)?,
                    },
                ))
            },
        )
    }

    /// When a note of each shared collection was last read, by scope, for
    /// those with a read.
    pub fn last_reads(&self) -> Result<HashMap<String, i64>, MemoryJournalError> {
        self.query_rows(
            "SELECT scope, MAX(last_read_ms) FROM memory_access \
             WHERE last_read_ms IS NOT NULL AND scope IN \
             (SELECT scope FROM memory_collections WHERE kind = 'shared') GROUP BY scope",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    pub(crate) fn connection(&self) -> &Connection {
        self.database.connection()
    }

    pub fn project_registry(&self) -> ProjectRegistry<'_> {
        self.database.project_registry()
    }

    pub fn spaces(&self) -> Spaces<'_> {
        self.database.spaces()
    }

    /// Read a consistent view of the collection rows, membership and registry.
    pub fn read_snapshot<T, E: From<MemoryJournalError>>(
        &self,
        read: impl FnOnce(&Self) -> Result<T, E>,
    ) -> Result<T, E> {
        let tx = self
            .connection()
            .unchecked_transaction()
            .map_err(MemoryJournalError::from)?;
        let result = read(self)?;
        tx.commit().map_err(MemoryJournalError::from)?;
        Ok(result)
    }

    /// Takes the write lock, waiting out other writers for the runtime
    /// contention budget rather than a single busy timeout. Only taking the
    /// lock is retried, so an effect run inside the transaction runs once.
    pub(crate) fn begin_write(
        &self,
        operation: &'static str,
    ) -> Result<Transaction<'_>, MemoryJournalError> {
        let retry = RuntimeRetry::new(None, &|| false);
        Ok(retry.run(operation, || {
            Ok(Transaction::new_unchecked(
                self.connection(),
                TransactionBehavior::Immediate,
            )?)
        })?)
    }

    pub(crate) fn write_one(
        &self,
        operation: &'static str,
        sql: &str,
        params: impl Params,
    ) -> Result<usize, MemoryJournalError> {
        let transaction = self.begin_write(operation)?;
        let changed = transaction.execute(sql, params)?;
        transaction.commit()?;
        Ok(changed)
    }

    fn query_rows<T, C: FromIterator<T>>(
        &self,
        sql: &str,
        params: impl Params,
        read: impl FnMut(&Row<'_>) -> Result<T, MemoryJournalError>,
    ) -> Result<C, MemoryJournalError> {
        self.connection()
            .prepare(sql)?
            .query_and_then(params, read)?
            .collect()
    }
}

/// Blanks the entries of note `name` in `scope` numbered up to `through`
/// and drops every node whose range ends after the first of them, with the
/// learned edits of the note and the conversations of every run that wrote
/// it and of every dream that read the scope.
pub(crate) fn blank(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
    through: i64,
) -> Result<ForgetReport, MemoryJournalError> {
    let address = match Collection::from_scope(scope) {
        Some(_) => format!("{scope}{SCOPE_SEPARATOR}{name}"),
        None => name.to_owned(),
    };
    let mut runs: Vec<i64> = transaction
        .prepare("SELECT run_id FROM memory_dream_scopes WHERE scope = ?1")?
        .query_map([scope], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let origins: Vec<String> = transaction
        .prepare(
            "SELECT DISTINCT origin FROM memory_entries WHERE scope = ?1 AND name = ?2 \
             AND seq <= ?3",
        )?
        .query_map(params![scope, name, through], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    runs.extend(origins.iter().filter_map(|origin| {
        match EntryOrigin::from_storage_name(origin)? {
            EntryOrigin::Learner(run) | EntryOrigin::Dream(run) => Some(run),
            _ => None,
        }
    }));
    transaction.execute(
        "UPDATE memory_dream_scopes SET forgotten = 1 WHERE scope = ?1",
        [scope],
    )?;
    let runs = Value::from(runs).to_string();
    // Both halves of a placement operation contain the same private image.
    // A proposed move has no transfer lineage yet, so walk its scoped pair.
    let matching =
        "SELECT run,op FROM memory_placement_moves WHERE name=?2 AND (source=?1 OR destination=?1)";
    // Let an in-flight or recovering transfer settle first. Its other endpoint
    // can still hold this image in its crash-recovery row.
    if transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_placement_moves m JOIN memory_pending p
         ON p.name=m.name AND p.scope IN (m.source,m.destination)
         WHERE m.name=?2 AND ?1 IN (m.source,m.destination))",
        params![scope, name],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(MemoryJournalError::StaleNote);
    }
    transaction.execute(
        &format!("DELETE FROM learning_edits WHERE (run_id,op) IN ({matching})"),
        params![scope, name],
    )?;
    transaction.execute(
        "DELETE FROM memory_placement_moves WHERE name=?2 AND (source=?1 OR destination=?1)",
        params![scope, name],
    )?;
    transaction.execute(
        "DELETE FROM learning_edits WHERE path = ?1 AND run_id IN (SELECT value FROM json_each(?2)) AND run_id NOT IN (SELECT run FROM memory_placement_guards)",
        params![address, runs],
    )?;
    transaction.execute(
        "DELETE FROM learning_transcripts WHERE run_id IN (SELECT value FROM json_each(?1))",
        [runs],
    )?;
    let nodes = transaction.execute(
        "DELETE FROM memory_nodes WHERE scope = ?1 AND idx >= ((SELECT min(seq) \
         FROM memory_entries WHERE scope = ?1 AND name = ?2 AND seq <= ?3) >> level)",
        params![scope, name, through],
    )?;
    let entries = transaction.execute(
        "UPDATE memory_entries SET body = '', heading = '', hash = NULL, forgotten = 1, \
         model = NULL, evidence = NULL WHERE scope = ?1 AND name = ?2 AND seq <= ?3 \
         AND forgotten = 0",
        params![scope, name, through],
    )?;
    Ok(ForgetReport { entries, nodes })
}

/// Refuses to change the notes of a shared collection that is gone, whose
/// folder would come back as General's.
pub(crate) fn writable(connection: &Connection, scope: &str) -> Result<(), MemoryJournalError> {
    match stands(connection, scope)? || Collection::from_scope(scope).is_none() {
        true => Ok(()),
        false => Err(MemoryJournalError::Gone(scope.to_owned())),
    }
}

/// Whether `scope` has a row, refused while its collection is being deleted.
pub(crate) fn stands(connection: &Connection, scope: &str) -> Result<bool, MemoryJournalError> {
    let deleting = connection
        .query_row(
            "SELECT deleting FROM memory_collections WHERE scope = ?1",
            [scope],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    match deleting {
        Some(true) => Err(MemoryJournalError::Deleting(scope.to_owned())),
        row => Ok(row.is_some()),
    }
}

pub(crate) fn purge_scope(
    transaction: &Transaction<'_>,
    scope: &str,
) -> Result<u64, MemoryJournalError> {
    let entries = transaction.execute("DELETE FROM memory_entries WHERE scope = ?1", [scope])?;
    transaction.execute("DELETE FROM memory_nodes WHERE scope = ?1", [scope])?;
    transaction.execute("DELETE FROM memory_nudges WHERE scope = ?1", [scope])?;
    transaction.execute("DELETE FROM memory_dream_days WHERE scope = ?1", [scope])?;
    transaction.execute("DELETE FROM memory_index WHERE scope = ?1", [scope])?;
    for table in NOTE_SIDE_TABLES {
        transaction.execute(&format!("DELETE FROM {table} WHERE scope = ?1"), [scope])?;
    }
    transaction.execute(
        "WITH bridges AS MATERIALIZED (SELECT i.from_scope, i.from_seq, i.cutoff, \
                 o.to_scope, o.to_seq FROM memory_transfers i JOIN memory_transfers o \
                 ON o.from_scope = i.to_scope AND o.name = i.name \
                 WHERE i.to_scope = ?1 AND o.from_seq = (SELECT min(from_seq) \
                    FROM memory_transfers WHERE from_scope = ?1 AND name = i.name \
                    AND from_seq > i.to_seq)) \
             UPDATE memory_transfers AS dest SET (from_scope, from_seq, cutoff) = \
                (b.from_scope, b.from_seq, b.cutoff) FROM bridges b \
             WHERE dest.to_scope = b.to_scope AND dest.to_seq = b.to_seq",
        [scope],
    )?;
    transaction.execute(
        "DELETE FROM memory_transfers WHERE from_scope = ?1 OR to_scope = ?1",
        [scope],
    )?;
    Ok(entries as u64)
}

/// Drops every row note `name` of `scope` keeps beside its entries.
fn drop_side_rows(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
) -> Result<(), MemoryJournalError> {
    for table in NOTE_SIDE_TABLES {
        transaction.execute(
            &format!("DELETE FROM {table} WHERE scope = ?1 AND name = ?2"),
            params![scope, name],
        )?;
    }
    transaction.execute(memory_index::FORGET_ROWS, params![scope, name])?;
    Ok(())
}

/// Erases what note `name` was before it reached `scope`, following its
/// moves back: in each scope it came through, its history up to the move
/// that took it on, and the sync of a collection hears of the Forget. A
/// scope where a note of that name lives again since keeps that newer note
/// and what it keeps beside it. Every move followed goes, and so do the
/// moves out of `scope`, whose history is gone.
fn erase_lineage(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
) -> Result<ForgetReport, MemoryJournalError> {
    let mut report = ForgetReport::default();
    let mut arrivals = vec![(scope.to_owned(), i64::MAX)];
    while let Some((into, through)) = arrivals.pop() {
        let moves: Vec<(String, i64, i64, Option<i64>)> = transaction
            .prepare(
                "SELECT from_scope, from_seq, to_seq, cutoff FROM memory_transfers \
                 WHERE to_scope = ?1 AND name = ?2 AND to_seq <= ?3",
            )?
            .query_map(params![into, name, through], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<_, _>>()?;
        for (from, from_seq, to_seq, cutoff) in moves {
            transaction.execute(
                "DELETE FROM memory_transfers WHERE to_scope = ?1 AND to_seq = ?2",
                params![into, to_seq],
            )?;
            if from != scope {
                report.add(blank(transaction, &from, name, from_seq)?);
                let reused: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM memory_entries WHERE scope = ?1 AND name = ?2 AND seq > ?3 AND kind = 'note')", params![from,name,from_seq], |row|row.get(0))?;
                if !reused {
                    drop_side_rows(transaction, &from, name)?;
                    memory_sync::erased(transaction, &from, name, None, Erasing::Erase)?;
                } else if let Some(cutoff) = cutoff
                    && let Some(collection) = Collection::from_scope(&from)
                {
                    memory_sync::erase_before_move(transaction, collection.as_str(), name, cutoff)?;
                }
            }
            arrivals.push((from, from_seq));
        }
    }
    transaction.execute(
        "DELETE FROM memory_transfers WHERE from_scope = ?1 AND name = ?2",
        params![scope, name],
    )?;
    Ok(report)
}

fn holds_live(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
) -> Result<bool, MemoryJournalError> {
    Ok(transaction
        .query_row(
            &format!("SELECT 1 FROM memory_entries WHERE scope = ?1 AND name = ?2 AND {LIVE}"),
            params![scope, name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// [`record`] for a change someone chose to make, never one found on disk: a
/// delete is marked as meant, unless the hub sync made it, so the sync sends
/// it on rather than restoring the note.
pub(crate) fn record_deliberate(
    transaction: &Transaction<'_>,
    scope: &str,
    change: &JournalChange,
    origin: &EntryOrigin,
) -> Result<Option<u64>, MemoryJournalError> {
    let seq = record(transaction, scope, change, &origin.storage_name())?;
    if seq.is_some()
        && matches!(change, JournalChange::Delete { .. })
        && *origin != EntryOrigin::Synced
    {
        memory_sync::mark_deleted(transaction, scope, change.name())?;
    }
    Ok(seq)
}

/// Keeps as lineage that note `name` moved from scope `from` to scope `to`,
/// `deleted` ending it in `from` and `written` beginning it in `to`, and
/// moves its access counts along.
pub(crate) fn record_transfer(
    transaction: &Transaction<'_>,
    [from, to]: [&str; 2],
    name: &str,
    [deleted, written]: [u64; 2],
    moved_ms: i64,
) -> Result<(), MemoryJournalError> {
    carry(transaction, from, to, name)?;
    let cutoff = match Collection::from_scope(from) {
        Some(collection) => memory_sync::move_boundary(transaction, collection.as_str(), name)?,
        None => None,
    };
    transaction.execute(
        "INSERT INTO memory_transfers (from_scope, to_scope, name, from_seq, to_seq, \
         moved_ms, cutoff) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            from,
            to,
            name,
            sql_integer(deleted, SEQ_FIELD)?,
            sql_integer(written, SEQ_FIELD)?,
            moved_ms,
            cutoff.map(|v| sql_integer(v, SEQ_FIELD)).transpose()?
        ],
    )?;
    Ok(())
}

/// Moves what note `name` keeps beside its entries from scope `from` to
/// scope `to`, over whatever `to` kept for a note of that name.
fn carry(
    transaction: &Transaction<'_>,
    from: &str,
    to: &str,
    name: &str,
) -> Result<(), MemoryJournalError> {
    for table in CARRIED_TABLES {
        transaction.execute(
            &format!("DELETE FROM {table} WHERE scope = ?1 AND name = ?2"),
            params![to, name],
        )?;
        transaction.execute(
            &format!("UPDATE {table} SET scope = ?2 WHERE scope = ?1 AND name = ?3"),
            params![from, to, name],
        )?;
    }
    Ok(())
}

/// Appends `change` unless it changes nothing, and returns its number. Drops
/// the note's pending row, so recovery never undoes what this records.
pub(crate) fn record(
    transaction: &Transaction<'_>,
    scope: &str,
    change: &JournalChange,
    origin: &str,
) -> Result<Option<u64>, MemoryJournalError> {
    transaction.execute(
        "DELETE FROM memory_pending WHERE scope = ?1 AND name = ?2",
        params![scope, change.name()],
    )?;
    let live: Option<[u8; 32]> = transaction
        .query_row(
            &format!("SELECT hash FROM memory_entries WHERE scope = ?1 AND name = ?2 AND {LIVE}"),
            params![scope, change.name()],
            |row| row.get(0),
        )
        .optional()?;
    let (kind, body, hash, provenance) = match change {
        JournalChange::Note {
            body, provenance, ..
        } => {
            let hash = body_hash(body);
            if live == Some(hash) {
                return Ok(None);
            }
            if live.is_none() && !origin.starts_with(REVERT_ORIGIN_PREFIX) {
                for table in CARRIED_TABLES {
                    transaction.execute(
                        &format!("DELETE FROM {table} WHERE scope = ?1 AND name = ?2"),
                        params![scope, change.name()],
                    )?;
                }
            }
            memory_sync::unmark_deleted(transaction, scope, change.name())?;
            (EntryKind::Note, body.as_str(), Some(hash), Some(provenance))
        }
        JournalChange::Delete { .. } if live.is_none() => return Ok(None),
        JournalChange::Delete { .. } => (EntryKind::Delete, "", None, None),
    };
    let evidence = provenance
        .filter(|provenance| !provenance.evidence.is_empty())
        .map(|provenance| Value::from(provenance.evidence.clone()).to_string());
    let seq = transaction.query_row_and_then(
        &format!(
            "INSERT INTO memory_entries \
             (scope, seq, kind, name, heading, hash, origin, created_ms, model, evidence, body) \
             VALUES (?1, ({NEXT_SEQ}), ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) RETURNING seq"
        ),
        params![
            scope,
            kind.storage_name(),
            change.name(),
            heading(body),
            hash,
            origin,
            change.created_ms(),
            provenance.and_then(|provenance| provenance.model.as_deref()),
            evidence,
            body
        ],
        |row| row_u64(row, 0, SEQ_FIELD),
    )?;
    Ok(Some(seq))
}

/// Reads a row selected with [`META_COLUMNS`].
fn entry_meta(row: &Row<'_>) -> Result<EntryMeta, MemoryJournalError> {
    let kind: String = row.get(1)?;
    let origin: String = row.get(5)?;
    Ok(EntryMeta {
        seq: row_u64(row, 0, SEQ_FIELD)?,
        kind: EntryKind::from_storage_name(&kind).ok_or_else(|| MemoryJournalError::Invalid {
            field: KIND_FIELD,
            value: kind,
        })?,
        name: row.get(2)?,
        heading: row.get(3)?,
        body_bytes: row_u64(row, 4, BODY_BYTES_FIELD)?,
        origin: EntryOrigin::from_storage_name(&origin).ok_or_else(|| {
            MemoryJournalError::Invalid {
                field: ORIGIN_FIELD,
                value: origin,
            }
        })?,
        created_ms: row.get(6)?,
        forgotten: row.get(7)?,
        provenance: Provenance {
            model: row.get(8)?,
            evidence: match row.get::<_, Option<String>>(9)? {
                Some(evidence) => {
                    serde_json::from_str(&evidence).map_err(|_| MemoryJournalError::Invalid {
                        field: EVIDENCE_FIELD,
                        value: evidence,
                    })?
                }
                None => Vec::new(),
            },
        },
    })
}

/// Reads a row selected with [`META_COLUMNS`] followed by the body.
fn entry(row: &Row<'_>) -> Result<Entry, MemoryJournalError> {
    Ok(Entry {
        meta: entry_meta(row)?,
        body: row.get(BODY_COLUMN)?,
    })
}

fn sql_integer(value: u64, field: &'static str) -> Result<i64, MemoryJournalError> {
    i64::try_from(value).map_err(|_| MemoryJournalError::Invalid {
        field,
        value: value.to_string(),
    })
}

pub(crate) fn row_u64(
    row: &Row<'_>,
    column: usize,
    field: &'static str,
) -> Result<u64, MemoryJournalError> {
    let value: i64 = row.get(column)?;
    u64::try_from(value).map_err(|_| MemoryJournalError::Invalid {
        field,
        value: value.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::io;
    use std::sync::Mutex;
    use std::sync::mpsc::{Sender, channel};
    use std::thread;

    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::activity::{Action, Filters, MAX_LIMIT, SCAN_LIMIT};
    use super::{
        APPEND_OPERATION, Access, Entry, EntryKind, EntryMeta, EntryOrigin, ForgetReport,
        JournalChange, MAX_ENTRY_BODY_BYTES, MAX_HEADING_BYTES, MAX_NODE_TEXT_BYTES, MemoryJournal,
        MemoryJournalError, Provenance, StoredNode, body_hash, heading,
    };
    use crate::StateDir;
    use crate::memory_collections::{Collection, CreatedBy};

    const SCOPE: &str = "project-a";
    const READER: &str = "session-a";
    const OTHER_SCOPE: &str = "project-b";
    const COLLECTION_SCOPE: &str = "global/team";
    const LINEAGE_ERASED: &str =
        "a forget must erase the note's history in every scope it moved through";
    const NEWER_NOTE_KEPT: &str = "a note of the name written after the move is another note";
    const SESSION: &str = "session-a";
    const NAME: &str = "build.md";
    const OTHER_NAME: &str = "style.md";
    const NEW_NAME: &str = "release.md";
    const MISSING_NAME: &str = "missing.md";
    const BODY: &str = "# Build\n\nRun make check before make test.";
    const HEADING: &str = "Build";
    const EDITED_BODY: &str = "# Build\n\nRun make lint as well.";
    const OTHER_BODY: &str = "Keep naïve and résumé spelled with accents.";
    const OWNER: &str = "owner-a";
    const OTHER_OWNER: &str = "owner-b";
    const SUMMARY: &str = "How to build and which spellings to keep.";
    const MODEL: &str = "fast-model";
    const EFFECT_ERROR: &str = "disk full";
    const CREATED_MS: i64 = 1_000;
    const NOW_MS: i64 = 2_000;
    const LEASE_MS: i64 = 500;
    const EXPIRY_MS: i64 = NOW_MS + LEASE_MS;
    const MISSING_SEQ: u64 = 99;
    const THROUGH: u64 = 8;
    const AUTHOR_MODEL: &str = "anthropic/claude-test";
    const EVIDENCE_REF: &str = "session/item";
    const FORGOTTEN_PROVENANCE: &str = "forget must purge who wrote the note and what it cites";
    const COUNTED_MISSING: &str = "a name without a live note must get no counts";
    const CONFIRM_APPENDED: &str = "a confirmation must never append an entry";
    const WRITERS: u64 = 4;
    const NOTES_PER_WRITER: u64 = 8;
    const PLACEMENT_RUN: i64 = 7;
    static RELEASE_HOLDER: Mutex<Option<Sender<()>>> = Mutex::new(None);

    fn placement_guard(journal: &MemoryJournal) {
        journal.connection().execute("INSERT INTO learning_runs(id,project,started_ms,from_ms,through_ms,outcome) VALUES (?1,'p',1,0,1,'running')", [PLACEMENT_RUN]).unwrap();
        journal.connection().execute("INSERT INTO memory_placement_guards(run,project,scopes,authority) VALUES (?1,'p','[]','')", [PLACEMENT_RUN]).unwrap();
    }

    #[test_case(None ; "all_visible_scopes")]
    #[test_case(Some(SCOPE) ; "moves_out_of_source")]
    fn activity_pairs_placement_by_sequence_and_skips_forgotten_history(filter: Option<&str>) {
        let (_root, _, journal) = fixture();
        let scopes = [SCOPE.to_owned(), OTHER_SCOPE.to_owned()];
        add_collection(&journal);
        placement_guard(&journal);
        append(&journal, SCOPE, note(NAME, BODY));
        append(&journal, SCOPE, note(NAME, EDITED_BODY));
        journal
            .transfer(
                SCOPE,
                OTHER_SCOPE,
                None,
                note(NAME, EDITED_BODY),
                &EntryOrigin::Dream(PLACEMENT_RUN),
                || Ok(()),
            )
            .unwrap();
        append(&journal, SCOPE, note(OTHER_NAME, BODY));
        append(&journal, COLLECTION_SCOPE, note(NEW_NAME, BODY));

        let first = journal.activity(&scopes, filter, None, 1).unwrap();
        assert_eq!(first.entries[0].name, OTHER_NAME);
        journal.forget(SCOPE, OTHER_NAME, || Ok(())).unwrap();
        let page = journal
            .activity(&scopes, filter, Some(first.next.unwrap()), MAX_LIMIT)
            .unwrap();
        let [moved, edited, created] = page.entries.as_slice() else {
            panic!("{:?}", page.entries)
        };
        assert_eq!(moved.action, Action::Moved);
        assert_eq!(moved.from.as_deref(), Some(SCOPE));
        assert_eq!(moved.scope, OTHER_SCOPE);
        assert!(moved.placement);
        assert_eq!(edited.action, Action::Edited);
        assert_eq!(created.action, Action::Created);
        assert!(!created.placement);
        assert_eq!(page.next, None);
        journal.forget(OTHER_SCOPE, NAME, || Ok(())).unwrap();
        assert!(
            journal
                .activity(&scopes, filter, None, MAX_LIMIT)
                .unwrap()
                .entries
                .is_empty()
        );
    }

    #[test_case(CREATED_MS - 1 ; "backdated_sync")]
    #[test_case(CREATED_MS ; "same_timestamp")]
    fn activity_orders_by_local_recording(sync_ms: i64) {
        let (_root, _, journal) = fixture();
        let scopes = [SCOPE.to_owned()];
        append(&journal, SCOPE, note(NAME, BODY));
        journal
            .append(
                SCOPE,
                JournalChange::Delete {
                    name: NAME.to_owned(),
                    created_ms: sync_ms,
                },
                &EntryOrigin::Synced,
                || Ok(()),
            )
            .unwrap();
        let page = journal.activity(&scopes, None, None, MAX_LIMIT).unwrap();
        assert_eq!(page.entries[0].action, Action::Deleted);
        assert_eq!(page.entries[0].origin, EntryOrigin::Synced);
        assert_eq!(page.entries[0].at_ms, sync_ms);
        let filters = Filters {
            scope: Some(SCOPE),
            action: Some("created"),
            by: Some("session"),
        };
        let creations = journal.activity(&scopes, filters, None, MAX_LIMIT).unwrap();
        let [original] = creations.entries.as_slice() else {
            panic!("{:?}", creations.entries)
        };
        assert!(!original.present);
        append(&journal, SCOPE, note(NAME, BODY));
        assert_eq!(
            journal.activity(&scopes, None, None, 1).unwrap().entries[0].action,
            Action::Created
        );
    }

    #[test_case(&[SCOPE, OTHER_SCOPE], None, Action::Moved, 2 ; "global_move")]
    #[test_case(&[SCOPE, OTHER_SCOPE], Some(SCOPE), Action::Moved, 2 ; "filtered_move_out")]
    #[test_case(&[SCOPE, OTHER_SCOPE], Some(OTHER_SCOPE), Action::Moved, 1 ; "filtered_move_in")]
    #[test_case(&[SCOPE], None, Action::Moved, 2 ; "global_departure")]
    #[test_case(&[SCOPE], Some(SCOPE), Action::Moved, 2 ; "filtered_departure")]
    #[test_case(&[OTHER_SCOPE], None, Action::Moved, 1 ; "global_arrival")]
    #[test_case(&[OTHER_SCOPE], Some(OTHER_SCOPE), Action::Moved, 1 ; "filtered_arrival")]
    fn activity_includes_moves_touching_visible_endpoints(
        visible: &[&str],
        filter: Option<&str>,
        action: Action,
        count: usize,
    ) {
        let (_root, _, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        journal
            .transfer(
                SCOPE,
                OTHER_SCOPE,
                None,
                note(NAME, BODY),
                &origin(),
                || Ok(()),
            )
            .unwrap();
        let scopes = visible.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let page = journal.activity(&scopes, filter, None, MAX_LIMIT).unwrap();
        assert_eq!(page.entries.len(), count);
        let entry = &page.entries[0];
        assert_eq!(entry.action, action);
        assert!(entry.present);
        for source in &page.entries[1..] {
            assert_eq!(source.scope, SCOPE);
            assert!(!source.present);
        }
        assert_eq!(
            entry.from.as_deref(),
            (action == Action::Moved).then_some(SCOPE)
        );
        assert_eq!(
            entry.scope,
            if action == Action::Deleted {
                SCOPE
            } else {
                OTHER_SCOPE
            }
        );
        assert_eq!(page.next, None);
    }

    #[test_case("learner", 1)]
    #[test_case("dream", 1)]
    #[test_case("placement", 1)]
    #[test_case("operator", 2)]
    #[test_case("session", 1)]
    #[test_case("synced", 1)]
    fn activity_filters_by_author_and_action(by: &str, count: usize) {
        let (_root, _, journal) = fixture();
        let visible = [SCOPE.to_owned()];
        placement_guard(&journal);
        let authors = [
            origin(),
            EntryOrigin::Learner(1),
            EntryOrigin::Dream(1),
            EntryOrigin::Dream(PLACEMENT_RUN),
            EntryOrigin::External,
            EntryOrigin::Import,
            EntryOrigin::Synced,
            EntryOrigin::Revert(1),
        ];
        for author in authors {
            let name = author.storage_name();
            journal
                .append(SCOPE, note(&name, BODY), &author, || Ok(()))
                .unwrap();
            journal
                .append(SCOPE, note(&name, EDITED_BODY), &author, || Ok(()))
                .unwrap();
        }
        let filters = Filters {
            by: Some(by),
            action: Some("edited"),
            scope: None,
        };
        let page = journal
            .activity(&visible, filters, None, MAX_LIMIT)
            .unwrap();
        assert_eq!(page.entries.len(), count);
        for edit in page.entries {
            assert_eq!(edit.action, Action::Edited);
            assert_eq!(edit.placement, by == "placement");
            let kind = edit.origin.storage_name();
            assert!(match by {
                "placement" => edit.origin == EntryOrigin::Dream(PLACEMENT_RUN),
                "operator" => matches!(edit.origin, EntryOrigin::Import | EntryOrigin::External),
                _ => kind.split(':').next() == Some(by),
            });
        }
    }

    #[test_case(SCAN_LIMIT - 1, false ; "last_candidate_matches")]
    #[test_case(SCAN_LIMIT, true ; "lookahead_matches")]
    #[test_case(SCAN_LIMIT + 1, true ; "beyond_lookahead")]
    fn activity_scans_to_the_boundary_then_resumes(noise_count: i64, resume: bool) {
        let (_root, _, journal) = fixture();
        let visible = [SCOPE.to_owned(), OTHER_SCOPE.to_owned()];
        append(&journal, SCOPE, note(NAME, BODY));
        let noise = (0..noise_count)
            .map(|i| note(&format!("{i}.md"), BODY))
            .collect::<Vec<_>>();
        journal
            .reconcile(OTHER_SCOPE, &noise, &origin(), |_| true)
            .unwrap();
        let page = journal
            .activity(&visible, Some(SCOPE), None, MAX_LIMIT)
            .unwrap();
        let page = if resume {
            assert!(page.entries.is_empty());
            journal
                .activity(&visible, Some(SCOPE), Some(page.next.unwrap()), MAX_LIMIT)
                .unwrap()
        } else {
            page
        };
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].name, NAME);
        assert_eq!(page.next, None);
    }

    fn fixture() -> (TempDir, StateDir, MemoryJournal) {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let journal = MemoryJournal::open(&state).unwrap();
        (root, state, journal)
    }

    /// Gives [`COLLECTION_SCOPE`] its row, as opening its notes does.
    fn add_collection(journal: &MemoryJournal) {
        let collection = Collection::from_scope(COLLECTION_SCOPE).unwrap();
        journal
            .collections()
            .ensure_shared(&collection, CreatedBy::System, None)
            .unwrap();
    }

    fn origin() -> EntryOrigin {
        EntryOrigin::Session(SESSION.to_owned())
    }

    fn note(name: &str, body: &str) -> JournalChange {
        JournalChange::Note {
            name: name.to_owned(),
            body: body.to_owned(),
            created_ms: CREATED_MS,
            provenance: Provenance::default(),
        }
    }

    fn provenance() -> Provenance {
        Provenance {
            model: Some(AUTHOR_MODEL.to_owned()),
            evidence: vec![EVIDENCE_REF.to_owned()],
        }
    }

    fn delete(name: &str) -> JournalChange {
        JournalChange::Delete {
            name: name.to_owned(),
            created_ms: CREATED_MS,
        }
    }

    fn append(journal: &MemoryJournal, scope: &str, change: JournalChange) -> Option<u64> {
        journal.append(scope, change, &origin(), || Ok(())).unwrap()
    }

    fn build(journal: &MemoryJournal, scope: &str, level: u32, index: u64) {
        assert!(
            journal
                .claim(scope, level, index, OWNER, NOW_MS, LEASE_MS)
                .unwrap()
        );
        assert!(
            journal
                .store_node(scope, level, index, OWNER, SUMMARY, MODEL, NOW_MS, THROUGH)
                .unwrap()
        );
    }

    fn node_keys(journal: &MemoryJournal, scope: &str) -> Vec<(u32, u64)> {
        journal
            .nodes(scope)
            .unwrap()
            .iter()
            .map(|node| (node.level, node.index))
            .collect()
    }

    fn seqs_and_bodies(entries: Vec<Entry>) -> Vec<(u64, String)> {
        entries
            .into_iter()
            .map(|entry| (entry.meta.seq, entry.body))
            .collect()
    }

    fn failing_effect() -> io::Result<()> {
        Err(io::Error::other(EFFECT_ERROR))
    }

    #[test]
    fn append_numbers_each_scope_without_gaps_and_skips_changes_that_change_nothing() {
        let (_root, _state, journal) = fixture();
        let appended = [
            note(NAME, BODY),
            note(NAME, BODY),
            delete(MISSING_NAME),
            note(NAME, EDITED_BODY),
            delete(NAME),
            delete(NAME),
            note(NAME, BODY),
        ]
        .map(|change| append(&journal, SCOPE, change));
        assert_eq!(
            appended,
            [Some(0), None, None, Some(1), Some(2), None, Some(3)]
        );
        assert_eq!(journal.len(SCOPE).unwrap(), 4);
        assert_eq!(append(&journal, OTHER_SCOPE, note(NAME, BODY)), Some(0));
    }

    #[test]
    fn concurrent_writers_share_one_gapless_numbering() {
        let (_root, state, journal) = fixture();
        thread::scope(|threads| {
            for writer in 0..WRITERS {
                let state = &state;
                threads.spawn(move || {
                    let journal = MemoryJournal::open(state).unwrap();
                    for note_index in 0..NOTES_PER_WRITER {
                        append(
                            &journal,
                            SCOPE,
                            note(&format!("{writer}-{note_index}"), BODY),
                        );
                    }
                });
            }
        });
        let seqs: Vec<u64> = journal
            .entries(SCOPE, 0)
            .unwrap()
            .iter()
            .map(|entry| entry.seq)
            .collect();
        assert_eq!(seqs, (0..WRITERS * NOTES_PER_WRITER).collect::<Vec<_>>());
    }

    #[test]
    fn failed_effects_leave_journal_and_tree_untouched() {
        let (_root, _state, journal) = fixture();
        let appended = journal.append(SCOPE, note(NAME, BODY), &origin(), failing_effect);
        assert!(
            matches!(appended, Err(MemoryJournalError::Io(error)) if error.to_string() == EFFECT_ERROR)
        );
        assert_eq!(journal.len(SCOPE).unwrap(), 0);

        append(&journal, SCOPE, note(NAME, BODY));
        build(&journal, SCOPE, 0, 0);
        let forgotten = journal.forget(SCOPE, NAME, failing_effect);
        assert!(
            matches!(forgotten, Err(MemoryJournalError::Io(error)) if error.to_string() == EFFECT_ERROR)
        );
        assert_eq!(journal.entry(SCOPE, 0).unwrap().unwrap().body, BODY);
        assert_eq!(node_keys(&journal, SCOPE), [(0, 0)]);
    }

    #[test]
    fn transfer_writes_the_target_and_deletes_the_source_together() {
        let (_root, _state, journal) = fixture();
        append(&journal, OTHER_SCOPE, note(OTHER_NAME, BODY));
        append(&journal, SCOPE, note(NAME, BODY));
        let effects = Cell::new(0);
        let moved = journal
            .transfer(
                SCOPE,
                OTHER_SCOPE,
                None,
                note(NAME, BODY),
                &origin(),
                || {
                    effects.set(effects.get() + 1);
                    Ok(())
                },
            )
            .unwrap();

        assert_eq!(moved, Some([1, 1]));
        assert_eq!(effects.get(), 1);
        assert!(journal.live(SCOPE, NAME).unwrap().is_none());
        assert_eq!(journal.live(OTHER_SCOPE, NAME).unwrap().unwrap().body, BODY);
    }

    fn forgotten_flags(journal: &MemoryJournal, scope: &str) -> Vec<bool> {
        journal
            .entries(scope, 0)
            .unwrap()
            .into_iter()
            .map(|entry| entry.forgotten)
            .collect()
    }

    #[test_case(false ; "all_scopes_present")]
    #[test_case(true ; "intermediate_mirror_purged")]
    fn forget_erases_the_history_of_every_scope_the_note_moved_through(purged: bool) {
        let (_root, _state, journal) = fixture();
        add_collection(&journal);
        append(&journal, SCOPE, note(NAME, BODY));
        append(&journal, SCOPE, note(NAME, EDITED_BODY));
        for (from, to) in [(SCOPE, COLLECTION_SCOPE), (COLLECTION_SCOPE, OTHER_SCOPE)] {
            journal
                .transfer(
                    from,
                    to,
                    None,
                    note(NAME, EDITED_BODY),
                    &origin(),
                    || Ok(()),
                )
                .unwrap()
                .unwrap();
        }
        append(&journal, SCOPE, note(NAME, OTHER_BODY));
        if purged {
            journal.purge(COLLECTION_SCOPE).unwrap();
        }

        let report = journal.forget(OTHER_SCOPE, NAME, || Ok(())).unwrap();

        assert_eq!(
            [SCOPE, COLLECTION_SCOPE, OTHER_SCOPE].map(|scope| forgotten_flags(&journal, scope)),
            [
                vec![true, true, true, false],
                if purged { vec![] } else { vec![true, true] },
                vec![true]
            ],
            "{LINEAGE_ERASED}"
        );
        assert_eq!(
            report.entries,
            if purged { 4 } else { 6 },
            "{LINEAGE_ERASED}"
        );
        assert_eq!(
            journal.live(SCOPE, NAME).unwrap().unwrap().body,
            OTHER_BODY,
            "{NEWER_NOTE_KEPT}"
        );
        let transfers: i64 = journal
            .connection()
            .query_row("SELECT count(*) FROM memory_transfers", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(transfers, 0, "{LINEAGE_ERASED}");
    }

    #[test_case(false ; "io_error")]
    #[test_case(true ; "source_revision_changed")]
    fn a_failed_transfer_changes_neither_scope(stale: bool) {
        let (_root, _state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        let moved = journal.transfer(
            SCOPE,
            OTHER_SCOPE,
            stale.then_some(1),
            note(NAME, BODY),
            &origin(),
            failing_effect,
        );

        assert!(matches!(
            (stale, moved),
            (false, Err(MemoryJournalError::Io(_))) | (true, Err(MemoryJournalError::StaleNote))
        ));
        assert_eq!(journal.len(SCOPE).unwrap(), 1);
        assert_eq!(journal.len(OTHER_SCOPE).unwrap(), 0);
    }

    #[test_case(NAME, true ; "taken")]
    #[test_case(MISSING_NAME, false ; "nothing_to_move")]
    fn transfer_runs_no_effect_unless_it_can_move(name: &str, taken: bool) {
        let (_root, _state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        append(&journal, OTHER_SCOPE, note(NAME, OTHER_BODY));
        let moved = journal.transfer(
            SCOPE,
            OTHER_SCOPE,
            None,
            note(name, BODY),
            &origin(),
            || panic!("{EFFECT_ERROR}"),
        );

        match taken {
            true => assert!(matches!(moved, Err(MemoryJournalError::Taken { .. }))),
            false => assert_eq!(moved.unwrap(), None),
        }
        assert_eq!(journal.len(SCOPE).unwrap(), 1);
        assert_eq!(journal.len(OTHER_SCOPE).unwrap(), 1);
    }

    #[test]
    fn oversized_notes_are_refused_before_any_effect_or_write() {
        let (_root, _state, journal) = fixture();
        let body = "x".repeat(MAX_ENTRY_BODY_BYTES + 1);
        let mut ran = false;
        let appended = journal.append(SCOPE, note(NAME, &body), &origin(), || {
            ran = true;
            Ok(())
        });
        assert!(
            matches!(appended, Err(MemoryJournalError::TooLarge { bytes, .. }) if bytes == body.len())
        );
        assert!(!ran);
        let reconciled = journal.reconcile(
            SCOPE,
            &[note(OTHER_NAME, BODY), note(NAME, &body)],
            &EntryOrigin::External,
            |_| true,
        );
        assert!(matches!(
            reconciled,
            Err(MemoryJournalError::TooLarge { .. })
        ));
        assert_eq!(journal.len(SCOPE).unwrap(), 0);
        assert_eq!(append(&journal, SCOPE, note(NAME, &body[1..])), Some(0));
    }

    #[test]
    fn entries_read_metadata_alone_and_bodies_read_only_the_numbers_named() {
        let (_root, _state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        journal
            .append(
                SCOPE,
                note(OTHER_NAME, OTHER_BODY),
                &EntryOrigin::External,
                || Ok(()),
            )
            .unwrap();
        append(&journal, SCOPE, delete(NAME));

        assert_eq!(
            journal.entries(SCOPE, 1).unwrap(),
            [
                EntryMeta {
                    seq: 1,
                    kind: EntryKind::Note,
                    name: OTHER_NAME.to_owned(),
                    heading: OTHER_BODY.to_owned(),
                    body_bytes: OTHER_BODY.len() as u64,
                    origin: EntryOrigin::External,
                    created_ms: CREATED_MS,
                    forgotten: false,
                    provenance: Provenance::default(),
                },
                EntryMeta {
                    seq: 2,
                    kind: EntryKind::Delete,
                    name: NAME.to_owned(),
                    heading: String::new(),
                    body_bytes: 0,
                    origin: origin(),
                    created_ms: CREATED_MS,
                    forgotten: false,
                    provenance: Provenance::default(),
                },
            ]
        );
        assert_eq!(
            seqs_and_bodies(journal.bodies(SCOPE, &[2, MISSING_SEQ, 0]).unwrap()),
            [(0, BODY.to_owned()), (2, String::new())]
        );
        assert_eq!(
            journal.entry(SCOPE, 0).unwrap().unwrap().meta.heading,
            HEADING
        );
        assert_eq!(journal.entry(SCOPE, MISSING_SEQ).unwrap(), None);
        assert_eq!(journal.entry(OTHER_SCOPE, 0).unwrap(), None);
    }

    #[test]
    fn a_note_keeps_its_model_and_evidence_and_forget_blanks_them() {
        let (_root, _state, journal) = fixture();
        let written = JournalChange::Note {
            name: NAME.to_owned(),
            body: BODY.to_owned(),
            created_ms: CREATED_MS,
            provenance: provenance(),
        };

        append(&journal, SCOPE, written);

        assert_eq!(
            journal.entries(SCOPE, 0).unwrap()[0].provenance,
            provenance()
        );
        assert_eq!(
            journal.live(SCOPE, NAME).unwrap().unwrap().meta.provenance,
            provenance()
        );
        journal.forget(SCOPE, NAME, || Ok(())).unwrap();
        assert_eq!(
            journal.entries(SCOPE, 0).unwrap()[0].provenance,
            Provenance::default(),
            "{FORGOTTEN_PROVENANCE}"
        );
    }

    #[test]
    fn recalls_and_reads_count_only_live_notes() {
        let (_root, _state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        append(&journal, SCOPE, note(OTHER_NAME, OTHER_BODY));

        journal
            .count_recalls(SCOPE, &[NAME, OTHER_NAME, MISSING_NAME])
            .unwrap();
        journal.count_recalls(SCOPE, &[NAME]).unwrap();
        assert!(journal.count_read(SCOPE, NAME, READER, NOW_MS).unwrap());
        assert!(!journal.count_read(SCOPE, NAME, READER, NOW_MS).unwrap());
        assert!(
            !journal
                .count_read(SCOPE, MISSING_NAME, READER, NOW_MS)
                .unwrap()
        );

        let accesses = journal.accesses(SCOPE).unwrap();
        assert_eq!(
            accesses[NAME],
            Access {
                recalled: 2,
                read: 1,
                last_read_ms: Some(NOW_MS),
                last_verified_ms: None,
            }
        );
        assert_eq!(accesses[OTHER_NAME].recalled, 1);
        assert!(!accesses.contains_key(MISSING_NAME), "{COUNTED_MISSING}");
        assert!(journal.accesses(OTHER_SCOPE).unwrap().is_empty());
    }

    #[test]
    fn last_reads_leave_out_the_notes_of_projects() {
        let (_root, _state, journal) = fixture();
        let collection = Collection::from_scope(COLLECTION_SCOPE).unwrap();
        journal
            .collections()
            .ensure_shared(&collection, CreatedBy::Operator, None)
            .unwrap();
        for scope in [SCOPE, COLLECTION_SCOPE] {
            append(&journal, scope, note(NAME, BODY));
            journal.count_read(scope, NAME, READER, NOW_MS).unwrap();
        }

        assert_eq!(
            journal.last_reads().unwrap(),
            HashMap::from([(COLLECTION_SCOPE.to_owned(), NOW_MS)])
        );
    }

    #[test]
    fn confirm_keeps_the_journal_as_it_is() {
        let (_root, _state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));

        assert!(journal.confirm(SCOPE, NAME, NOW_MS).unwrap());
        assert!(!journal.confirm(SCOPE, MISSING_NAME, NOW_MS).unwrap());

        assert_eq!(journal.len(SCOPE).unwrap(), 1, "{CONFIRM_APPENDED}");
        assert_eq!(
            journal.accesses(SCOPE).unwrap()[NAME].last_verified_ms,
            Some(NOW_MS)
        );
    }

    #[test_case(EntryOrigin::Revert(7), Some(1) ; "an_undo_brings_them_back")]
    #[test_case(origin(), None ; "a_new_note_starts_anew")]
    fn a_transfer_moves_the_access_counts_and_a_delete_keeps_them_for_an_undo(
        back: EntryOrigin,
        recalled: Option<u64>,
    ) {
        let (_root, _state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        journal.count_recalls(SCOPE, &[NAME]).unwrap();

        journal
            .transfer(
                SCOPE,
                OTHER_SCOPE,
                None,
                note(NAME, BODY),
                &origin(),
                || Ok(()),
            )
            .unwrap();

        assert!(journal.accesses(SCOPE).unwrap().is_empty());
        assert_eq!(journal.accesses(OTHER_SCOPE).unwrap()[NAME].recalled, 1);
        append(&journal, OTHER_SCOPE, delete(NAME));
        assert!(journal.accesses(OTHER_SCOPE).unwrap().is_empty());
        journal
            .append(OTHER_SCOPE, note(NAME, BODY), &back, || Ok(()))
            .unwrap();
        assert_eq!(
            journal
                .accesses(OTHER_SCOPE)
                .unwrap()
                .get(NAME)
                .map(|access| access.recalled),
            recalled
        );
    }

    #[test_case(true ; "forget")]
    #[test_case(false ; "purge")]
    fn forget_and_purge_drop_the_access_counts(forget: bool) {
        let (_root, _state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        append(&journal, OTHER_SCOPE, note(NAME, BODY));
        journal.count_recalls(SCOPE, &[NAME]).unwrap();
        journal.count_recalls(OTHER_SCOPE, &[NAME]).unwrap();

        match forget {
            true => drop(journal.forget(SCOPE, NAME, || Ok(())).unwrap()),
            false => drop(journal.purge(SCOPE).unwrap()),
        }

        assert!(journal.accesses(SCOPE).unwrap().is_empty());
        assert_eq!(journal.accesses(OTHER_SCOPE).unwrap()[NAME].recalled, 1);
    }

    #[test_case(EntryOrigin::Session(SESSION.to_owned()); "session")]
    #[test_case(EntryOrigin::External; "external")]
    #[test_case(EntryOrigin::Import; "import")]
    #[test_case(EntryOrigin::Learner(42); "learner")]
    #[test_case(EntryOrigin::Dream(43); "dream")]
    #[test_case(EntryOrigin::Revert(44); "revert")]
    fn origin_survives_storage(origin: EntryOrigin) {
        let (_root, _state, journal) = fixture();
        journal
            .append(SCOPE, note(NAME, BODY), &origin, || Ok(()))
            .unwrap();
        assert_eq!(journal.entries(SCOPE, 0).unwrap()[0].origin, origin);
    }

    #[test]
    fn current_keeps_each_names_newest_live_note() {
        let (_root, _state, journal) = fixture();
        for change in [
            note(NAME, BODY),
            note(OTHER_NAME, OTHER_BODY),
            note(NAME, EDITED_BODY),
            delete(OTHER_NAME),
            note(NEW_NAME, BODY),
        ] {
            append(&journal, SCOPE, change);
        }
        assert_eq!(
            seqs_and_bodies(journal.current(SCOPE).unwrap()),
            [(2, EDITED_BODY.to_owned()), (4, BODY.to_owned())]
        );
        assert_eq!(
            journal.current_hashes(SCOPE).unwrap(),
            HashMap::from([
                (NAME.to_owned(), body_hash(EDITED_BODY)),
                (NEW_NAME.to_owned(), body_hash(BODY)),
            ])
        );
    }

    #[test]
    fn reconcile_appends_only_what_changed_through_any_journal() {
        let (_root, state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        append(&journal, SCOPE, note(OTHER_NAME, OTHER_BODY));
        let changes = [
            note(NAME, BODY),
            delete(OTHER_NAME),
            delete(MISSING_NAME),
            note(NEW_NAME, EDITED_BODY),
        ];
        assert_eq!(
            journal
                .reconcile(SCOPE, &changes, &EntryOrigin::External, |_| true)
                .unwrap(),
            [2, 3]
        );
        let other = MemoryJournal::open(&state).unwrap();
        assert!(
            other
                .reconcile(SCOPE, &changes, &EntryOrigin::External, |_| true)
                .unwrap()
                .is_empty()
        );
        assert_eq!(journal.len(SCOPE).unwrap(), 4);
    }

    #[test]
    fn claim_leases_a_node_to_one_owner_until_it_expires_or_is_built() {
        let (_root, _state, journal) = fixture();
        assert!(journal.claim(SCOPE, 0, 0, OWNER, NOW_MS, LEASE_MS).unwrap());
        assert_eq!(
            journal.nodes(SCOPE).unwrap(),
            [StoredNode {
                level: 0,
                index: 0,
                text: None,
                model: None,
                created_ms: NOW_MS,
                lease_owner: Some(OWNER.to_owned()),
                lease_expires_ms: Some(EXPIRY_MS),
                through: None,
            }]
        );
        assert!(
            !journal
                .claim(SCOPE, 0, 0, OTHER_OWNER, EXPIRY_MS - 1, LEASE_MS)
                .unwrap()
        );
        assert!(
            journal
                .claim(SCOPE, 0, 0, OWNER, EXPIRY_MS - 1, LEASE_MS)
                .unwrap()
        );
        assert!(
            !journal
                .claim(SCOPE, 0, 0, OTHER_OWNER, EXPIRY_MS, LEASE_MS)
                .unwrap()
        );
        let renewed_expiry = EXPIRY_MS - 1 + LEASE_MS;
        assert!(
            journal
                .claim(SCOPE, 0, 0, OTHER_OWNER, renewed_expiry, LEASE_MS)
                .unwrap()
        );
        assert!(
            !journal
                .store_node(SCOPE, 0, 0, OWNER, SUMMARY, MODEL, renewed_expiry, THROUGH)
                .unwrap()
        );
        assert!(
            journal
                .store_node(
                    SCOPE,
                    0,
                    0,
                    OTHER_OWNER,
                    SUMMARY,
                    MODEL,
                    renewed_expiry,
                    THROUGH
                )
                .unwrap()
        );
        assert!(
            !journal
                .claim(SCOPE, 0, 0, OWNER, i64::MAX, LEASE_MS)
                .unwrap()
        );
        assert_eq!(
            journal.nodes(SCOPE).unwrap(),
            [StoredNode {
                level: 0,
                index: 0,
                text: Some(SUMMARY.to_owned()),
                model: Some(MODEL.to_owned()),
                created_ms: renewed_expiry,
                lease_owner: None,
                lease_expires_ms: None,
                through: Some(THROUGH),
            }]
        );
    }

    #[test]
    fn holder_stores_its_expired_lease_and_release_frees_only_its_own_unbuilt_node() {
        let (_root, _state, journal) = fixture();
        journal.claim(SCOPE, 1, 2, OWNER, NOW_MS, LEASE_MS).unwrap();
        journal.release(SCOPE, 1, 2, OTHER_OWNER).unwrap();
        assert_eq!(node_keys(&journal, SCOPE), [(1, 2)]);
        journal.release(SCOPE, 1, 2, OWNER).unwrap();
        assert!(journal.nodes(SCOPE).unwrap().is_empty());

        journal.claim(SCOPE, 1, 2, OWNER, NOW_MS, LEASE_MS).unwrap();
        assert!(
            journal
                .store_node(SCOPE, 1, 2, OWNER, SUMMARY, MODEL, EXPIRY_MS, THROUGH)
                .unwrap()
        );
        journal.release(SCOPE, 1, 2, OWNER).unwrap();
        assert_eq!(node_keys(&journal, SCOPE), [(1, 2)]);
    }

    #[test]
    fn store_node_refuses_an_oversized_summary() {
        let (_root, _state, journal) = fixture();
        journal.claim(SCOPE, 0, 0, OWNER, NOW_MS, LEASE_MS).unwrap();
        let text = "x".repeat(MAX_NODE_TEXT_BYTES + 1);
        let stored = journal.store_node(SCOPE, 0, 0, OWNER, &text, MODEL, NOW_MS, THROUGH);
        assert!(
            matches!(stored, Err(MemoryJournalError::NodeTooLarge { bytes, .. }) if bytes == text.len())
        );
        assert!(
            journal
                .store_node(SCOPE, 0, 0, OWNER, &text[1..], MODEL, NOW_MS, THROUGH)
                .unwrap()
        );
    }

    #[test]
    fn forget_blanks_the_names_entries_and_drops_every_node_reaching_past_its_first_entry() {
        let (_root, _state, journal) = fixture();
        for change in [
            note(OTHER_NAME, OTHER_BODY),
            note(NEW_NAME, BODY),
            note(NAME, BODY),
            note(NAME, EDITED_BODY),
        ] {
            append(&journal, SCOPE, change);
        }
        for (level, index) in [(0, 0), (0, 1), (0, 2), (0, 3), (1, 0), (1, 1), (2, 0)] {
            build(&journal, SCOPE, level, index);
        }
        journal.claim(SCOPE, 0, 4, OWNER, NOW_MS, LEASE_MS).unwrap();
        build(&journal, OTHER_SCOPE, 0, 2);

        let mut ran = false;
        let report = journal
            .forget(SCOPE, NAME, || {
                ran = true;
                Ok(())
            })
            .unwrap();

        assert!(ran);
        assert_eq!(
            report,
            ForgetReport {
                entries: 2,
                nodes: 5
            }
        );
        assert_eq!(node_keys(&journal, SCOPE), [(0, 0), (0, 1), (1, 0)]);
        assert_eq!(node_keys(&journal, OTHER_SCOPE), [(0, 2)]);
        for entry in journal.bodies(SCOPE, &[2, 3]).unwrap() {
            assert_eq!(entry.body, "");
            assert_eq!(entry.meta.heading, "");
            assert_eq!(entry.meta.body_bytes, 0);
            assert!(entry.meta.forgotten);
        }
        let live: Vec<String> = journal
            .current(SCOPE)
            .unwrap()
            .into_iter()
            .map(|entry| entry.meta.name)
            .collect();
        assert_eq!(live, [OTHER_NAME, NEW_NAME]);
        assert_eq!(
            journal.forget(SCOPE, NAME, || Ok(())).unwrap(),
            ForgetReport::default()
        );
        assert_eq!(
            journal.forget(SCOPE, MISSING_NAME, || Ok(())).unwrap(),
            ForgetReport::default()
        );
    }

    #[test]
    fn purge_removes_only_that_scopes_journal_and_tree() {
        let (_root, _state, journal) = fixture();
        append(&journal, SCOPE, note(NAME, BODY));
        append(&journal, SCOPE, note(OTHER_NAME, OTHER_BODY));
        append(&journal, OTHER_SCOPE, note(NAME, BODY));
        build(&journal, SCOPE, 0, 0);
        build(&journal, OTHER_SCOPE, 0, 0);

        assert_eq!(journal.purge(SCOPE).unwrap(), 2);

        assert_eq!(journal.len(SCOPE).unwrap(), 0);
        assert!(journal.nodes(SCOPE).unwrap().is_empty());
        assert_eq!(journal.len(OTHER_SCOPE).unwrap(), 1);
        assert_eq!(node_keys(&journal, OTHER_SCOPE), [(0, 0)]);
    }

    /// Gives up on the lock at once, as an expired busy timeout would, and
    /// lets the other writer finish.
    fn release_holder_and_give_up(_attempts: i32) -> bool {
        if let Some(release) = RELEASE_HOLDER.lock().unwrap().take() {
            release.send(()).unwrap();
        }
        false
    }

    #[test]
    fn a_write_outlasts_a_busy_timeout_and_runs_its_effect_once() {
        let (_root, state, mut journal) = fixture();
        let (release, released) = channel();
        let (locked, holding) = channel();
        *RELEASE_HOLDER.lock().unwrap() = Some(release);
        let holder = thread::spawn(move || {
            let holder = MemoryJournal::open(&state).unwrap();
            let transaction = holder.begin_write(APPEND_OPERATION).unwrap();
            locked.send(()).unwrap();
            released.recv().unwrap();
            transaction.commit().unwrap();
        });
        holding.recv().unwrap();
        journal
            .database
            .connection_mut()
            .busy_handler(Some(release_holder_and_give_up))
            .unwrap();
        let effects = Cell::new(0);

        let seq = journal
            .append(SCOPE, note(NAME, BODY), &origin(), || {
                effects.set(effects.get() + 1);
                Ok(())
            })
            .unwrap();

        holder.join().unwrap();
        assert_eq!(seq, Some(0));
        assert_eq!(effects.get(), 1);
    }

    #[test_case("# Build\n\nRun make.", "Build"; "markdown_heading")]
    #[test_case("\n\n  First line  \nsecond", "First line"; "first_line_with_text")]
    #[test_case("#\n##  \nTitle", "Title"; "bare_markers_skipped")]
    #[test_case("---\nname: build\n---\n\n## Build steps", "Build steps"; "frontmatter_skipped")]
    #[test_case("---\nname: build", "---"; "unclosed_fence_is_text")]
    #[test_case("", ""; "empty")]
    fn heading_is_the_first_line_with_text(body: &str, expected: &str) {
        assert_eq!(heading(body), expected);
    }

    #[test]
    fn heading_is_cut_at_a_character_boundary() {
        let body = format!("a{}", "é".repeat(MAX_HEADING_BYTES));
        assert_eq!(
            heading(&body),
            format!("a{}", "é".repeat((MAX_HEADING_BYTES - 1) / 2))
        );
    }
}
