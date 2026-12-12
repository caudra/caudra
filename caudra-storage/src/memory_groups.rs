//! Changes to several notes that stand or fall together, as dreaming makes
//! them and a revert undoes them, and the cue words a note is also found by.
//!
//! A group names the version every note it touches must hold, and changes
//! nothing when one of them moved. Its files are rewritten in two steps: the
//! notes' bodies before and after are committed as pending first, then the
//! files are written and the journal records them in one transaction that
//! clears the pending rows. Each pending row belongs to its group, which owns
//! it for a short lease and applies only while it still does. A process that
//! dies between the two leaves the rows, and once their lease lapses
//! [`MemoryJournal::recover`] puts back every file that holds what the group
//! was writing, provided the journal still holds what the group found.
//! Recording, deleting or forgetting a note drops its pending row, so
//! recovery never undoes a later change nor brings a deleted note back.

use std::collections::{HashMap, HashSet};
use std::io;

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::id::OwnerId;
use crate::learning::{LearningEdit, Proposal, RUNNING};
use crate::memory_journal::{
    EntryKind, EntryOrigin, JournalChange, MemoryJournal, MemoryJournalError, Provenance,
    live_note, record_deliberate, record_transfer, writable,
};
use crate::memory_sync::{self, SyncLedger};
mod placement;

/// A note as the journal keeps it, without legacy YAML frontmatter. Files
/// and the two undo images in a placement operation keep the original text.
pub fn journal_body(content: &str) -> &str {
    let Some(rest) = content
        .trim_start()
        .strip_prefix("---")
        .and_then(|s| s.strip_prefix('\n').or_else(|| s.strip_prefix("\r\n")))
    else {
        return content;
    };
    rest.split_once("\n---")
        .map_or(content, |(_, body)| body.trim_start_matches(['\n', '\r']))
}

const PENDING_OPERATION: &str = "memory group pending";
const GROUP_OPERATION: &str = "memory group apply";
const RECOVER_OPERATION: &str = "memory group recover";
const CLAIM_OPERATION: &str = "memory note claim";
const PROPOSE_OPERATION: &str = "memory group propose";
const DREAM_DAY_OPERATION: &str = "memory dream day";
const DREAMED_OPERATION: &str = "memory note dreamed";
const STABLE_OPERATION: &str = "memory note stable";
const DREAM_SCOPES_OPERATION: &str = "memory dream scopes";
const CUES_FIELD: &str = "note cues";
/// The latest body of note `?2` in scope `?1`, when it is live.
const LATEST_BODY: &str = "SELECT CASE WHEN kind = 'note' AND forgotten = 0 THEN body END \
     FROM memory_entries WHERE scope = ?1 AND name = ?2 ORDER BY seq DESC LIMIT 1";
/// The hash of the latest body of note `?2` in scope `?1`, when it is live.
const LATEST_HASH: &str = "SELECT hash FROM memory_entries WHERE scope = ?1 AND name = ?2 \
     ORDER BY seq DESC LIMIT 1";
/// How long a group owns its pending rows before recovery may take them.
pub const PENDING_LEASE_MS: i64 = 60_000;

/// Part of schema 62: the pending side of a group's file writes, each note's
/// cue words, the sessions that read each note, the version of each note
/// judged stable, which dreaming run holds a note, the scopes each dream read
/// and whether a note was forgotten from one since, and the operation each
/// learned edit belongs to.
pub(crate) const DREAM_SCHEMA: &str = r#"
CREATE TABLE memory_pending (
    scope      TEXT NOT NULL,
    name       TEXT NOT NULL,
    before     TEXT,
    before_hash BLOB,
    after      TEXT,
    owner      TEXT NOT NULL,
    until_ms   INTEGER NOT NULL,
    PRIMARY KEY(scope, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_cues (
    scope TEXT NOT NULL,
    name  TEXT NOT NULL,
    cues  TEXT NOT NULL CHECK(json_valid(cues)),
    PRIMARY KEY(scope, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_claims (
    scope    TEXT NOT NULL,
    name     TEXT NOT NULL,
    run_id   INTEGER NOT NULL,
    until_ms INTEGER NOT NULL,
    PRIMARY KEY(scope, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_dream_days (
    scope      TEXT PRIMARY KEY,
    dreamed_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_dreamed (
    scope      TEXT NOT NULL,
    name       TEXT NOT NULL,
    hash       BLOB NOT NULL,
    dreamed_ms INTEGER NOT NULL,
    PRIMARY KEY(scope, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_stable (
    scope TEXT NOT NULL,
    name  TEXT NOT NULL,
    hash  BLOB NOT NULL,
    PRIMARY KEY(scope, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_reads (
    scope   TEXT NOT NULL,
    name    TEXT NOT NULL,
    session TEXT NOT NULL,
    read_ms INTEGER NOT NULL,
    PRIMARY KEY(scope, name, session)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_dream_scopes (
    run_id INTEGER NOT NULL REFERENCES learning_runs(id) ON DELETE CASCADE,
    scope     TEXT NOT NULL,
    forgotten INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(scope, run_id)
) STRICT, WITHOUT ROWID;
ALTER TABLE learning_edits ADD COLUMN op INTEGER;
ALTER TABLE learning_edits ADD COLUMN proposal TEXT;
"#;

/// What a note must hold for its group to apply: its body, and its cues
/// when they are checked too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub body: Holds,
    pub cues: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    /// Whatever it holds, or nothing.
    Any,
    /// No live note, and none that was forgotten since its last entry, so a
    /// group never brings a forgotten note back.
    Absent,
    /// A live body with this hash.
    Body([u8; 32]),
    /// No live note, a forgotten one included, as the sync writes a note
    /// another machine made.
    NoLive,
    /// A note whose file went: its latest entry is a live body with this
    /// hash, or a delete that no Forget made, as the sync writes back a
    /// note it holds.
    Lost([u8; 32]),
    /// The deletion dreaming run `run` made, still the note's latest entry:
    /// never a later one, and never a note forgotten since.
    RemovedBy(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyChange {
    Keep,
    Write(String),
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteChange {
    pub name: String,
    pub expected: Expected,
    pub body: BodyChange,
    /// The note's cue words after, `None` to leave them.
    pub cues: Option<Vec<String>>,
    /// When the note was last found still true, `None` to leave it.
    pub verified: Option<Verified>,
}

/// A note's last verification moving from `from` to `to`, provided it is
/// still `from`. `None` is never verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verified {
    pub from: Option<i64>,
    pub to: Option<i64>,
}

/// A group, the scope it changes, and the exact text of each file it writes
/// before, which recovery writes back; a note `images` leaves out gets its
/// journal body.
pub struct ScopedGroup<'a> {
    pub scope: &'a str,
    pub group: &'a ChangeGroup,
    pub images: &'a HashMap<String, Option<String>>,
}

/// What the learning ledger records with a group, in the same transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ledger {
    Silent,
    /// Operation `op` of run `run_id` made these edits. The group applies
    /// only while the run is still running under `owner`'s live lease and
    /// claims every note it expects to find.
    Applied {
        run_id: i64,
        owner: String,
        op: i64,
        edits: Vec<LearningEdit>,
    },
    /// These `(run_id, seq)` edits are undone at `at_ms`.
    Reverted {
        edits: Vec<(i64, i64)>,
        at_ms: i64,
    },
    /// These `(run_id, seq)` proposed edits are accepted and applied.
    Accepted {
        edits: Vec<(i64, i64)>,
    },
    /// The memory sync's rows for a note it writes.
    Sync(SyncLedger),
}

/// A note one group of an [`MemoryJournal::apply_groups`] call removes from
/// scope `from` and another writes into scope `to`, kept as lineage as a
/// transfer is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub from: String,
    pub to: String,
    pub name: String,
}

/// The dream run operation a change that is no group of notes belongs to:
/// it applies only while run `run_id` is still running under `owner`'s live
/// lease at `now_ms`, and records `edits` as operation `op`'s.
#[derive(Debug, Clone)]
pub struct RunLedger<'a> {
    pub run_id: i64,
    pub owner: &'a str,
    pub op: i64,
    pub edits: &'a [LearningEdit],
    pub now_ms: i64,
}

impl RunLedger<'_> {
    /// Whether the run still holds its lease, and then records its edits,
    /// as `proposal` when given.
    pub(crate) fn record(
        &self,
        transaction: &Transaction<'_>,
        proposal: Option<Proposal>,
    ) -> Result<bool, MemoryJournalError> {
        if !run_live(transaction, self.run_id, self.owner, self.now_ms)? {
            return Ok(false);
        }
        insert_edits(transaction, self.run_id, self.op, self.edits, proposal)?;
        Ok(true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeGroup {
    pub changes: Vec<NoteChange>,
    pub origin: EntryOrigin,
    pub provenance: Provenance,
    pub ledger: Ledger,
    pub now_ms: i64,
}

impl ChangeGroup {
    fn written(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.changes.iter().filter_map(|change| match &change.body {
            BodyChange::Keep => None,
            BodyChange::Write(body) => Some((change.name.as_str(), Some(body.as_str()))),
            BodyChange::Remove => Some((change.name.as_str(), None)),
        })
    }
}

/// A note a group was rewriting when its process stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub name: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl MemoryJournal {
    /// Applies `group` to `scope` when every note still holds what it
    /// expects: runs `effect`, which rewrites the files, records each body
    /// change, the cues and the verification, and the ledger, all in one
    /// transaction. `None` when a note moved, another group is rewriting one
    /// of its notes, or recovery took its pending rows, and nothing changed.
    /// A failed effect leaves pending rows that [`Self::recover`] takes at
    /// once. `images` holds the exact text of each file before, which
    /// recovery writes back; a note it leaves out gets its journal body.
    pub fn apply_group(
        &self,
        scope: &str,
        group: &ChangeGroup,
        images: &HashMap<String, Option<String>>,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Option<Vec<u64>>, MemoryJournalError> {
        self.apply_groups(
            &[ScopedGroup {
                scope,
                group,
                images,
            }],
            &[],
            effect,
        )
    }

    /// [`Self::apply_group`] for groups in several scopes, which apply
    /// together or not at all, keeping each of `moves` as lineage once both
    /// of its changes were recorded.
    pub fn apply_groups(
        &self,
        groups: &[ScopedGroup<'_>],
        moves: &[Moved],
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Option<Vec<u64>>, MemoryJournalError> {
        let changes: Vec<Vec<JournalChange>> = groups
            .iter()
            .map(|part| {
                part.group
                    .written()
                    .map(|(name, body)| journal_change(name, body, part.group))
                    .collect()
            })
            .collect();
        changes
            .iter()
            .flatten()
            .try_for_each(JournalChange::validate)?;
        let owner = OwnerId::generate().to_string();
        if !self.stage(groups, moves, &owner)? {
            return Ok(None);
        }
        self.commit_staged(groups, &changes, moves, &owner, effect)
    }

    /// The second step of [`Self::apply_groups`], once `owner` staged
    /// `groups`.
    fn commit_staged(
        &self,
        groups: &[ScopedGroup<'_>],
        changes: &[Vec<JournalChange>],
        moves: &[Moved],
        owner: &str,
        effect: impl FnOnce() -> io::Result<()>,
    ) -> Result<Option<Vec<u64>>, MemoryJournalError> {
        let transaction = self.begin_write(GROUP_OPERATION)?;
        if !placement::intact(&transaction, groups, moves)? {
            clear_pending(&transaction, owner)?;
            transaction.commit()?;
            return Ok(None);
        }
        for part in groups {
            writable(&transaction, part.scope)?;
            if !holds(&transaction, part.scope, &part.group.changes)?
                || !ledger_holds(&transaction, part.scope, part.group)?
                || !owns(&transaction, part.scope, part.group, owner)?
            {
                clear_pending(&transaction, owner)?;
                transaction.commit()?;
                return Ok(None);
            }
        }
        if let Err(error) = effect() {
            drop(transaction);
            self.write_one(
                RECOVER_OPERATION,
                "UPDATE memory_pending SET until_ms = 0 WHERE owner = ?1",
                [owner],
            )?;
            return Err(error.into());
        }
        let mut seqs = Vec::new();
        let mut recorded: HashMap<(&str, &str), u64> = HashMap::new();
        for (part, changes) in groups.iter().zip(changes) {
            for change in changes {
                let name = change.name();
                let normalized;
                let change = if let JournalChange::Note {
                    name,
                    body,
                    created_ms,
                    provenance,
                } = change
                    && placement::protected(&transaction, &part.group.ledger)?
                    && journal_body(body) != body
                {
                    normalized = JournalChange::Note {
                        name: name.clone(),
                        body: journal_body(body).to_owned(),
                        created_ms: *created_ms,
                        provenance: provenance.clone(),
                    };
                    &normalized
                } else {
                    change
                };
                let seq = record_deliberate(&transaction, part.scope, change, &part.group.origin)?;
                if let Some(seq) = seq {
                    recorded.insert((part.scope, name), seq);
                }
                seqs.extend(seq);
            }
            for change in &part.group.changes {
                if let Some(cues) = &change.cues {
                    set_cues(&transaction, part.scope, &change.name, cues)?;
                }
                if let Some(verified) = change.verified {
                    transaction.execute(
                        "INSERT INTO memory_access (scope, name, last_verified_ms) \
                         VALUES (?1, ?2, ?3) ON CONFLICT(scope, name) \
                         DO UPDATE SET last_verified_ms = excluded.last_verified_ms",
                        params![part.scope, change.name, verified.to],
                    )?;
                }
            }
            write_ledger(&transaction, &part.group.ledger)?;
        }
        for moved in moves {
            let seq = |scope: &str| recorded.get(&(scope, moved.name.as_str())).copied();
            if let (Some(deleted), Some(written)) = (seq(&moved.from), seq(&moved.to)) {
                let moved_ms = groups.first().map_or(0, |part| part.group.now_ms);
                record_transfer(
                    &transaction,
                    [&moved.from, &moved.to],
                    &moved.name,
                    [deleted, written],
                    moved_ms,
                )?;
            }
        }
        clear_pending(&transaction, owner)?;
        transaction.commit()?;
        Ok(Some(seqs))
    }

    /// Commits the before and after of each note `groups` write as pending,
    /// owned by `owner`. False, and nothing staged, when a note moved or
    /// another group has one of them pending.
    fn stage(
        &self,
        groups: &[ScopedGroup<'_>],
        moves: &[Moved],
        owner: &str,
    ) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(PENDING_OPERATION)?;
        if !placement::intact(&transaction, groups, moves)? {
            return Ok(false);
        }
        for part in groups {
            writable(&transaction, part.scope)?;
            let (scope, group) = (part.scope, part.group);
            if !holds(&transaction, scope, &group.changes)?
                || !ledger_holds(&transaction, scope, group)?
            {
                return Ok(false);
            }
            for (name, after) in group.written() {
                let image = part.images.get(name);
                let staged = transaction.execute(
                    &format!(
                        "INSERT INTO memory_pending \
                         (scope, name, before, before_hash, after, owner, until_ms) \
                         VALUES (?1, ?2, CASE WHEN ?6 THEN ?7 ELSE ({LATEST_BODY}) END, \
                         ({LATEST_HASH}), ?3, ?4, ?5) ON CONFLICT(scope, name) DO NOTHING"
                    ),
                    params![
                        scope,
                        name,
                        after,
                        owner,
                        group.now_ms + PENDING_LEASE_MS,
                        image.is_some(),
                        image.cloned().flatten(),
                    ],
                )?;
                if staged == 0 {
                    return Ok(false);
                }
            }
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Hands every pending note of `scope` whose owner's lease lapsed by
    /// `now_ms` to `restore` while holding the write lock, then drops those
    /// rows, but for the notes `restore` answers false for, which stay
    /// pending for a later try. A note whose journal moved past what its
    /// group found is never handed over. Returns how many rows recovery
    /// took.
    pub fn recover(
        &self,
        scope: &str,
        now_ms: i64,
        mut restore: impl FnMut(&Pending) -> io::Result<bool>,
    ) -> Result<usize, MemoryJournalError> {
        let transaction = self.begin_write(RECOVER_OPERATION)?;
        let pending: Vec<Pending> = transaction
            .prepare(
                "SELECT name, before, after FROM memory_pending WHERE scope = ?1 AND until_ms <= ?2",
            )?
            .query_map(params![scope, now_ms], |row| {
                Ok(Pending {
                    name: row.get(0)?,
                    before: row.get(1)?,
                    after: row.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let mut kept = Vec::new();
        for note in &pending {
            let unmoved = transaction
                .query_row(
                    &format!(
                        "SELECT 1 FROM memory_pending WHERE scope = ?1 AND name = ?2 \
                         AND before_hash IS ({LATEST_HASH})"
                    ),
                    params![scope, note.name],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if unmoved && !restore(note)? {
                kept.push(note.name.as_str());
            }
        }
        let taken = pending.len() - kept.len();
        transaction.execute(
            "DELETE FROM memory_pending WHERE scope = ?1 AND until_ms <= ?2 \
             AND name NOT IN (SELECT value FROM json_each(?3))",
            params![scope, now_ms, Value::from(kept).to_string()],
        )?;
        transaction.commit()?;
        Ok(taken)
    }

    /// Lets the lease of every pending note of `scope` lapse, as time does
    /// once the process that took it died.
    #[cfg(debug_assertions)]
    pub fn lapse_pending(&self, scope: &str) -> Result<(), MemoryJournalError> {
        self.write_one(
            RECOVER_OPERATION,
            "UPDATE memory_pending SET until_ms = 0 WHERE scope = ?1",
            [scope],
        )?;
        Ok(())
    }

    /// The notes of `scope` a group has pending, which reconcile leaves to
    /// the group or to recovery.
    pub fn pending(&self, scope: &str) -> Result<HashSet<String>, MemoryJournalError> {
        self.connection()
            .prepare("SELECT name FROM memory_pending WHERE scope = ?1")?
            .query_and_then([scope], |row| Ok(row.get(0)?))?
            .collect()
    }

    /// Every live note's cue words, by name.
    pub fn cues(&self, scope: &str) -> Result<HashMap<String, Vec<String>>, MemoryJournalError> {
        self.connection()
            .prepare(&format!(
                "SELECT name, cues FROM memory_cues WHERE scope = ?1 AND {}",
                live_note("memory_cues")
            ))?
            .query_and_then([scope], |row| {
                let cues: String = row.get(1)?;
                let parsed =
                    serde_json::from_str(&cues).map_err(|_| MemoryJournalError::Invalid {
                        field: CUES_FIELD,
                        value: cues,
                    })?;
                Ok((row.get(0)?, parsed))
            })?
            .collect()
    }

    /// Claims `names` for run `run_id` until `until_ms`, unless another run
    /// holds a claim that has not lapsed by `now_ms`. Returns those claimed.
    pub fn claim_notes(
        &self,
        scope: &str,
        names: &[String],
        run_id: i64,
        now_ms: i64,
        until_ms: i64,
    ) -> Result<Vec<String>, MemoryJournalError> {
        let transaction = self.begin_write(CLAIM_OPERATION)?;
        let mut claimed = Vec::new();
        for name in names {
            let taken = transaction.execute(
                "INSERT INTO memory_claims (scope, name, run_id, until_ms) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(scope, name) DO UPDATE SET run_id = excluded.run_id, \
                 until_ms = excluded.until_ms WHERE run_id = excluded.run_id OR until_ms <= ?5",
                params![scope, name, run_id, until_ms, now_ms],
            )?;
            if taken > 0 {
                claimed.push(name.clone());
            }
        }
        transaction.commit()?;
        Ok(claimed)
    }

    /// Records that dream run `run_id` may read `scopes`, before any of
    /// their text enters its prompt, so Forgetting a note of one finds the
    /// run's conversation and stops the run.
    pub fn enter_dream(&self, run_id: i64, scopes: &[&str]) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(DREAM_SCOPES_OPERATION)?;
        for scope in scopes {
            transaction.execute(
                "INSERT OR IGNORE INTO memory_dream_scopes (run_id, scope) VALUES (?1, ?2)",
                params![run_id, scope],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// The notes of `scope` another run than `run_id` holds at `now_ms`.
    pub fn claimed(
        &self,
        scope: &str,
        run_id: i64,
        now_ms: i64,
    ) -> Result<HashSet<String>, MemoryJournalError> {
        self.connection()
            .prepare(
                "SELECT name FROM memory_claims WHERE scope = ?1 AND run_id != ?2 AND until_ms > ?3",
            )?
            .query_and_then(params![scope, run_id, now_ms], |row| Ok(row.get(0)?))?
            .collect()
    }

    /// Whether a dream took `scope` at or after `since_ms`.
    pub fn dreamed_since(&self, scope: &str, since_ms: i64) -> Result<bool, MemoryJournalError> {
        Ok(self
            .connection()
            .query_row(
                "SELECT 1 FROM memory_dream_days WHERE scope = ?1 AND dreamed_ms >= ?2",
                params![scope, since_ms],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Takes `scope` for a dream at `now_ms` unless one took it at or after
    /// `since_ms`. False when one did.
    pub fn take_dream_day(
        &self,
        scope: &str,
        now_ms: i64,
        since_ms: i64,
    ) -> Result<bool, MemoryJournalError> {
        Ok(self.write_one(
            DREAM_DAY_OPERATION,
            "INSERT INTO memory_dream_days (scope, dreamed_ms) VALUES (?1, ?2) \
             ON CONFLICT(scope) DO UPDATE SET dreamed_ms = excluded.dreamed_ms \
             WHERE dreamed_ms < ?3",
            params![scope, now_ms, since_ms],
        )? > 0)
    }

    /// Records that a dream reread each note at `now_ms` in the version
    /// whose body hashes to the hash beside it.
    pub fn mark_dreamed(
        &self,
        scope: &str,
        notes: &[(String, [u8; 32])],
        now_ms: i64,
    ) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(DREAMED_OPERATION)?;
        for (name, hash) in notes {
            transaction.execute(
                "INSERT INTO memory_dreamed (scope, name, hash, dreamed_ms) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(scope, name) DO UPDATE SET hash = excluded.hash, \
                 dreamed_ms = excluded.dreamed_ms",
                params![scope, name, hash, now_ms],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Records that the version of each note whose body hashes to the hash
    /// beside it was judged to stay true on its own.
    pub fn mark_stable(
        &self,
        scope: &str,
        notes: &[(String, [u8; 32])],
    ) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(STABLE_OPERATION)?;
        for (name, hash) in notes {
            transaction.execute(
                "INSERT INTO memory_stable (scope, name, hash) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(scope, name) DO UPDATE SET hash = excluded.hash",
                params![scope, name, hash],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// The hash of the version of each note last judged stable, by name.
    pub fn stable(&self, scope: &str) -> Result<HashMap<String, [u8; 32]>, MemoryJournalError> {
        self.connection()
            .prepare("SELECT name, hash FROM memory_stable WHERE scope = ?1")?
            .query_and_then([scope], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    }

    /// When a dream last reread each note, by name, with the hash of the
    /// version it read.
    pub fn dreamed(
        &self,
        scope: &str,
    ) -> Result<HashMap<String, ([u8; 32], i64)>, MemoryJournalError> {
        self.connection()
            .prepare("SELECT name, hash, dreamed_ms FROM memory_dreamed WHERE scope = ?1")?
            .query_and_then([scope], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect()
    }

    /// Records the edits of `group`, an operation of a dream run, proposed for
    /// the user to accept or reject rather than applied. False, and nothing
    /// recorded, when a note moved or the run no longer holds them.
    pub fn propose(&self, scope: &str, group: &ChangeGroup) -> Result<bool, MemoryJournalError> {
        self.propose_groups(&[(scope, group)])
    }

    /// [`Self::propose`] for groups in several scopes, as one proposal.
    pub fn propose_groups(
        &self,
        parts: &[(&str, &ChangeGroup)],
    ) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(PROPOSE_OPERATION)?;
        if !placement::may_propose(&transaction, parts)? {
            return Ok(false);
        }
        for (scope, group) in parts {
            let Ledger::Applied {
                run_id, op, edits, ..
            } = &group.ledger
            else {
                return Ok(false);
            };
            if !holds(&transaction, scope, &group.changes)?
                || !ledger_holds(&transaction, scope, group)?
            {
                return Ok(false);
            }
            insert_edits(&transaction, *run_id, *op, edits, Some(Proposal::Open))?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Records `run`'s edits as an open proposal, which changes nothing
    /// until it is accepted. False, and nothing recorded, once the run lost
    /// its lease.
    pub fn propose_edits(&self, run: &RunLedger<'_>) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(PROPOSE_OPERATION)?;
        if !run.record(&transaction, Some(Proposal::Open))? {
            return Ok(false);
        }
        transaction.commit()?;
        Ok(true)
    }

    /// When a dream last took `scope`, `None` when none ever did.
    pub fn dream_day(&self, scope: &str) -> Result<Option<i64>, MemoryJournalError> {
        Ok(self
            .connection()
            .query_row(
                "SELECT dreamed_ms FROM memory_dream_days WHERE scope = ?1",
                [scope],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Lets go of every note run `run_id` holds.
    pub fn release_claims(&self, run_id: i64) -> Result<(), MemoryJournalError> {
        self.write_one(
            CLAIM_OPERATION,
            "DELETE FROM memory_claims WHERE run_id = ?1",
            [run_id],
        )?;
        Ok(())
    }
}

fn journal_change(name: &str, body: Option<&str>, group: &ChangeGroup) -> JournalChange {
    match body {
        Some(body) => JournalChange::Note {
            name: name.to_owned(),
            body: body.to_owned(),
            created_ms: group.now_ms,
            provenance: group.provenance.clone(),
        },
        None => JournalChange::Delete {
            name: name.to_owned(),
            created_ms: group.now_ms,
        },
    }
}

/// Whether every note holds what its change expects.
fn holds(
    transaction: &Transaction<'_>,
    scope: &str,
    changes: &[NoteChange],
) -> Result<bool, MemoryJournalError> {
    for change in changes {
        let latest: Option<(Option<[u8; 32]>, bool, String, String)> = transaction
            .query_row(
                "SELECT hash, forgotten, kind, origin FROM memory_entries \
                 WHERE scope = ?1 AND name = ?2 ORDER BY seq DESC LIMIT 1",
                params![scope, change.name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let held = match (change.expected.body, latest) {
            (Holds::Any, _) | (Holds::Absent, None | Some((None, false, _, _))) => true,
            (Holds::Absent, Some(_)) => false,
            (Holds::NoLive, latest) => latest.is_none_or(|(hash, ..)| hash.is_none()),
            (Holds::Lost(expected), latest) => latest.is_some_and(|(hash, forgotten, ..)| {
                hash == Some(expected) || (hash.is_none() && !forgotten)
            }),
            (Holds::Body(expected), latest) => latest.and_then(|(hash, ..)| hash) == Some(expected),
            (Holds::RemovedBy(run), latest) => {
                latest.is_some_and(|(_, forgotten, kind, origin)| {
                    !forgotten
                        && kind == EntryKind::Delete.storage_name()
                        && origin == EntryOrigin::Dream(run).storage_name()
                })
            }
        };
        if !held {
            return Ok(false);
        }
        if let Some(verified) = change.verified {
            let last: Option<i64> = transaction
                .query_row(
                    "SELECT last_verified_ms FROM memory_access WHERE scope = ?1 AND name = ?2",
                    params![scope, change.name],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if last != verified.from {
                return Ok(false);
            }
        }
        if let Some(expected) = &change.expected.cues {
            let cues: Option<String> = transaction
                .query_row(
                    "SELECT cues FROM memory_cues WHERE scope = ?1 AND name = ?2",
                    params![scope, change.name],
                    |row| row.get(0),
                )
                .optional()?;
            let cues: Vec<String> = cues
                .and_then(|cues| serde_json::from_str(&cues).ok())
                .unwrap_or_default();
            if &cues != expected {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn set_cues(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
    cues: &[String],
) -> Result<(), MemoryJournalError> {
    match cues.is_empty() {
        true => transaction.execute(
            "DELETE FROM memory_cues WHERE scope = ?1 AND name = ?2",
            params![scope, name],
        )?,
        false => transaction.execute(
            "INSERT INTO memory_cues (scope, name, cues) VALUES (?1, ?2, ?3) \
             ON CONFLICT(scope, name) DO UPDATE SET cues = excluded.cues",
            params![scope, name, Value::from(cues.to_vec()).to_string()],
        )?,
    };
    Ok(())
}

fn clear_pending(transaction: &Transaction<'_>, owner: &str) -> Result<(), MemoryJournalError> {
    transaction.execute("DELETE FROM memory_pending WHERE owner = ?1", [owner])?;
    Ok(())
}

/// Whether `owner` still holds the pending row of every note `group` writes.
fn owns(
    transaction: &Transaction<'_>,
    scope: &str,
    group: &ChangeGroup,
    owner: &str,
) -> Result<bool, MemoryJournalError> {
    for (name, _) in group.written() {
        let owned = transaction
            .query_row(
                "SELECT 1 FROM memory_pending WHERE scope = ?1 AND name = ?2 AND owner = ?3",
                params![scope, name, owner],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !owned {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether run `run_id` is still running under `owner`'s live lease and
/// claims every note of `group` that it expects to find.
fn run_holds(
    transaction: &Transaction<'_>,
    scope: &str,
    group: &ChangeGroup,
    run_id: i64,
    owner: &str,
) -> Result<bool, MemoryJournalError> {
    if !run_live(transaction, run_id, owner, group.now_ms)?
        || !crate::memory_placement::guard_holds(transaction, run_id)?
    {
        return Ok(false);
    }
    for change in &group.changes {
        if change.expected.body == Holds::Absent {
            continue;
        }
        let claimed = transaction
            .query_row(
                "SELECT 1 FROM memory_claims \
                 WHERE scope = ?1 AND name = ?2 AND run_id = ?3 AND until_ms > ?4",
                params![scope, change.name, run_id, group.now_ms],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !claimed {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether run `run_id` is still running under `owner`'s lease at `now_ms`,
/// and no note was forgotten from a scope it reads since it began.
pub(crate) fn run_live(
    transaction: &Transaction<'_>,
    run_id: i64,
    owner: &str,
    now_ms: i64,
) -> Result<bool, MemoryJournalError> {
    Ok(transaction
        .query_row(
            "SELECT 1 FROM learning_runs JOIN learning_projects USING (project) \
             WHERE id = ?1 AND outcome = ?2 AND lease_owner = ?3 AND lease_until_ms > ?4 \
             AND NOT EXISTS (SELECT 1 FROM memory_dream_scopes \
             WHERE memory_dream_scopes.run_id = ?1 AND forgotten = 1)",
            params![run_id, RUNNING, owner, now_ms],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether every ledger row the group settles is still as it found it: a
/// dream's run still holds what it changes, a revert's edits are not
/// reverted yet, an acceptance's are still open.
fn ledger_holds(
    transaction: &Transaction<'_>,
    scope: &str,
    group: &ChangeGroup,
) -> Result<bool, MemoryJournalError> {
    let (edits, condition) = match &group.ledger {
        Ledger::Silent => return Ok(true),
        Ledger::Sync(sync) => return memory_sync::ledger_holds(transaction, scope, sync),
        Ledger::Applied {
            run_id, owner, op, ..
        } => {
            if !crate::memory_placement::item_holds(transaction, *run_id, *op)? {
                return Ok(false);
            }
            return run_holds(transaction, scope, group, *run_id, owner);
        }
        Ledger::Reverted { edits, .. } => (edits, "reverted_ms IS NULL".to_owned()),
        Ledger::Accepted { edits } => (
            edits,
            format!("proposal = '{}'", Proposal::Open.storage_name()),
        ),
    };
    for (run_id, seq) in edits {
        if !crate::memory_placement::guard_holds(transaction, *run_id)?
            || !crate::memory_placement::scope_holds(transaction, *run_id, scope)?
        {
            return Ok(false);
        }
        let found = transaction
            .query_row(
                &format!(
                    "SELECT 1 FROM learning_edits WHERE run_id = ?1 AND seq = ?2 AND {condition}"
                ),
                params![run_id, seq],
                |_| Ok(()),
            )
            .optional()?;
        if found.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn insert_edits(
    transaction: &Transaction<'_>,
    run_id: i64,
    op: i64,
    edits: &[LearningEdit],
    proposal: Option<Proposal>,
) -> Result<(), MemoryJournalError> {
    crate::memory_placement::record_effect(transaction, run_id, op, proposal.is_some())?;
    for edit in edits {
        transaction.execute(
            "INSERT INTO learning_edits \
             (run_id, seq, target, path, before, after, evidence, op, proposal) VALUES \
             (?1, (SELECT coalesce(max(seq) + 1, 0) FROM learning_edits WHERE run_id = ?1), \
             ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                run_id,
                edit.target,
                edit.path,
                edit.before,
                edit.after,
                edit.evidence,
                op,
                proposal.map(Proposal::storage_name)
            ],
        )?;
    }
    Ok(())
}

fn write_ledger(transaction: &Transaction<'_>, ledger: &Ledger) -> Result<(), MemoryJournalError> {
    match ledger {
        Ledger::Silent => {}
        Ledger::Sync(sync) => memory_sync::write_ledger(transaction, sync)?,
        Ledger::Applied {
            run_id, op, edits, ..
        } => insert_edits(transaction, *run_id, *op, edits, None)?,
        Ledger::Accepted { edits } => {
            for (run_id, seq) in edits {
                transaction.execute(
                    "UPDATE learning_edits SET proposal = ?3 WHERE run_id = ?1 AND seq = ?2",
                    params![run_id, seq, Proposal::Accepted.storage_name()],
                )?;
            }
        }
        Ledger::Reverted { edits, at_ms } => {
            for (run_id, seq) in edits {
                transaction.execute(
                    "UPDATE learning_edits SET reverted_ms = ?3 \
                     WHERE run_id = ?1 AND seq = ?2 AND reverted_ms IS NULL",
                    params![run_id, seq, at_ms],
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};

    use super::*;
    use crate::StateDir;
    use test_case::test_case;

    use crate::learning::{DREAM, FinishedRun, LearningStore};
    use crate::memory_journal::body_hash;

    const SCOPE: &str = "project-a";
    const KEPT: &str = "kept.md";
    const MERGED: &str = "merged.md";
    const KEPT_BODY: &str = "# Kept\nRun make check.";
    const MERGED_BODY: &str = "# Merged\nRun make check first.";
    const JOINED_BODY: &str = "# Kept\nRun make check first.";
    const EDITED_BODY: &str = "# Kept\nRun make lint.";
    const KEPT_FILE: &str = "---\ndescription: kept\n---\n# Kept\nRun make check.";
    const CUE: &str = "lint";
    const RUN: i64 = 7;
    const NOW_MS: i64 = 1_000;
    const LATER_MS: i64 = 2_000;
    const MOVED: &str = "a note that moved since the group was planned rejects the whole group";
    const LIVE_GROUP: &str = "recovery never takes the rows of a group whose lease is live";
    const TAKEN_OVER: &str = "a group whose rows recovery took applies nothing";
    const OWNER: &str = "group-a";
    const OTHER_OWNER: &str = "group-b";
    const OTHER_SCOPE: &str = "project-b";
    const TRANSCRIPT: &str = r#"[{"role":"user","content":"dream"}]"#;
    const CHANGED_AFTER_FORGET: &str =
        "a dream that read a scope a note was forgotten from changes nothing after";

    fn journal() -> (TempDir, MemoryJournal) {
        let root = tempdir().unwrap();
        let journal = MemoryJournal::open(&StateDir::from_path(root.path().into())).unwrap();
        for (name, body) in [(KEPT, KEPT_BODY), (MERGED, MERGED_BODY)] {
            journal
                .append(
                    SCOPE,
                    JournalChange::Note {
                        name: name.to_owned(),
                        body: body.to_owned(),
                        created_ms: NOW_MS,
                        provenance: Provenance::default(),
                    },
                    &EntryOrigin::External,
                    || Ok(()),
                )
                .unwrap();
        }
        (root, journal)
    }

    fn change(name: &str, expected: &str, body: BodyChange) -> NoteChange {
        NoteChange {
            name: name.to_owned(),
            expected: Expected {
                body: Holds::Body(body_hash(expected)),
                cues: None,
            },
            body,
            cues: None,
            verified: None,
        }
    }

    fn merge() -> ChangeGroup {
        ChangeGroup {
            changes: vec![
                change(KEPT, KEPT_BODY, BodyChange::Write(JOINED_BODY.to_owned())),
                change(MERGED, MERGED_BODY, BodyChange::Remove),
            ],
            origin: EntryOrigin::Dream(RUN),
            provenance: Provenance::default(),
            ledger: Ledger::Silent,
            now_ms: NOW_MS,
        }
    }

    fn live(journal: &MemoryJournal, name: &str) -> Option<String> {
        journal.live(SCOPE, name).unwrap().map(|entry| entry.body)
    }

    #[test]
    fn a_group_applies_whole() {
        let (_root, journal) = journal();

        let seqs = journal
            .apply_group(SCOPE, &merge(), &HashMap::new(), || Ok(()))
            .unwrap();

        assert_eq!(seqs.map(|seqs| seqs.len()), Some(2));
        assert_eq!(live(&journal, KEPT).as_deref(), Some(JOINED_BODY));
        assert_eq!(live(&journal, MERGED), None);
        assert!(journal.pending(SCOPE).unwrap().is_empty());
    }

    #[test]
    fn a_moved_note_rejects_the_whole_group() {
        let (_root, journal) = journal();
        let mut group = merge();
        group.changes[1].expected.body = Holds::Body(body_hash(EDITED_BODY));

        let applied = journal
            .apply_group(SCOPE, &group, &HashMap::new(), || panic!("{MOVED}"))
            .unwrap();

        assert_eq!(applied, None, "{MOVED}");
        assert_eq!(live(&journal, KEPT).as_deref(), Some(KEPT_BODY));
        assert_eq!(live(&journal, MERGED).as_deref(), Some(MERGED_BODY));
    }

    #[test]
    fn a_failed_effect_leaves_what_recovery_restores() {
        let (_root, journal) = journal();

        let images = HashMap::from([(KEPT.to_owned(), Some(KEPT_FILE.to_owned()))]);

        let failed = journal.apply_group(SCOPE, &merge(), &images, || Err(io::Error::other(MOVED)));

        assert!(failed.is_err());
        let mut pending = Vec::new();
        assert_eq!(
            journal
                .recover(SCOPE, NOW_MS, |note| {
                    pending.push(note.clone());
                    Ok(true)
                })
                .unwrap(),
            2
        );
        assert_eq!(
            pending[0],
            Pending {
                name: KEPT.to_owned(),
                before: Some(KEPT_FILE.to_owned()),
                after: Some(JOINED_BODY.to_owned()),
            }
        );
        assert_eq!(pending[1].before.as_deref(), Some(MERGED_BODY));
        assert!(journal.pending(SCOPE).unwrap().is_empty());
        assert_eq!(live(&journal, MERGED).as_deref(), Some(MERGED_BODY));
    }

    #[test]
    fn a_note_recovery_cannot_read_yet_stays_pending_for_the_next_try() {
        let (_root, journal) = journal();
        let images = HashMap::from([(KEPT.to_owned(), Some(KEPT_FILE.to_owned()))]);
        let failed = journal.apply_group(SCOPE, &merge(), &images, || Err(io::Error::other(MOVED)));

        let taken = journal
            .recover(SCOPE, NOW_MS, |note| Ok(note.name != KEPT))
            .unwrap();

        assert!(failed.is_err());
        assert_eq!(taken, 1);
        assert_eq!(
            journal.pending(SCOPE).unwrap(),
            HashSet::from([KEPT.to_owned()])
        );
    }

    #[test]
    fn recovery_waits_for_a_live_group_and_the_group_yields_once_it_took_over() {
        let (root, journal) = journal();
        let other = MemoryJournal::open(&StateDir::from_path(root.path().into())).unwrap();
        let group = merge();
        let changes: Vec<JournalChange> = group
            .written()
            .map(|(name, body)| journal_change(name, body, &group))
            .collect();
        let images = HashMap::new();
        let parts = [ScopedGroup {
            scope: SCOPE,
            group: &group,
            images: &images,
        }];
        assert!(journal.stage(&parts, &[], OWNER).unwrap());

        let early = other
            .recover(SCOPE, NOW_MS, |_| panic!("{LIVE_GROUP}"))
            .unwrap();
        assert_eq!(early, 0, "{LIVE_GROUP}");
        assert!(!other.stage(&parts, &[], OTHER_OWNER).unwrap());
        let lapsed = other
            .recover(SCOPE, NOW_MS + PENDING_LEASE_MS, |_| Ok(true))
            .unwrap();

        assert_eq!(lapsed, 2);
        let committed = journal
            .commit_staged(&parts, &[changes], &[], OWNER, || panic!("{TAKEN_OVER}"))
            .unwrap();
        assert_eq!(committed, None, "{TAKEN_OVER}");
        assert_eq!(live(&journal, KEPT).as_deref(), Some(KEPT_BODY));
    }

    #[test]
    fn recording_a_note_drops_its_pending_row() {
        let (_root, journal) = journal();
        let _ = journal.apply_group(SCOPE, &merge(), &HashMap::new(), || {
            Err(io::Error::other(MOVED))
        });

        journal
            .append(
                SCOPE,
                JournalChange::Delete {
                    name: MERGED.to_owned(),
                    created_ms: LATER_MS,
                },
                &EntryOrigin::External,
                || Ok(()),
            )
            .unwrap();

        assert_eq!(
            journal.pending(SCOPE).unwrap(),
            HashSet::from([KEPT.to_owned()])
        );
    }

    #[test]
    fn forget_drops_a_pending_row() {
        let (_root, journal) = journal();
        let _ = journal.apply_group(SCOPE, &merge(), &HashMap::new(), || {
            Err(io::Error::other(MOVED))
        });

        journal.forget(SCOPE, MERGED, || Ok(())).unwrap();

        let mut names = Vec::new();
        journal
            .recover(SCOPE, NOW_MS, |note| {
                names.push(note.name.clone());
                Ok(true)
            })
            .unwrap();
        assert_eq!(names, [KEPT]);
    }

    #[test]
    fn a_forgotten_note_is_never_absent() {
        let (_root, journal) = journal();
        journal.forget(SCOPE, MERGED, || Ok(())).unwrap();
        let group = ChangeGroup {
            changes: vec![NoteChange {
                name: MERGED.to_owned(),
                expected: Expected {
                    body: Holds::Absent,
                    cues: None,
                },
                body: BodyChange::Write(MERGED_BODY.to_owned()),
                cues: None,
                verified: None,
            }],
            ..merge()
        };

        assert_eq!(
            journal
                .apply_group(SCOPE, &group, &HashMap::new(), || Ok(()))
                .unwrap(),
            None
        );
        assert_eq!(live(&journal, MERGED), None);
    }

    #[test]
    fn cues_change_with_the_group_and_go_with_the_note() {
        let (_root, journal) = journal();
        let mut group = merge();
        group.changes.truncate(1);
        group.changes[0].body = BodyChange::Keep;
        group.changes[0].cues = Some(vec![CUE.to_owned()]);

        journal
            .apply_group(SCOPE, &group, &HashMap::new(), || Ok(()))
            .unwrap();

        assert_eq!(journal.cues(SCOPE).unwrap()[KEPT], [CUE]);
        group.changes[0].expected.cues = Some(Vec::new());
        assert_eq!(
            journal
                .apply_group(SCOPE, &group, &HashMap::new(), || Ok(()))
                .unwrap(),
            None
        );
        journal.forget(SCOPE, KEPT, || Ok(())).unwrap();
        assert!(journal.cues(SCOPE).unwrap().is_empty());
    }

    #[test]
    fn the_ledger_records_and_reverts_in_the_group() {
        let (root, journal) = journal();
        let learning = LearningStore::open(&StateDir::from_path(root.path().into())).unwrap();
        let run = learning
            .begin(SCOPE, SCOPE, NOW_MS, NOW_MS, 0, DREAM, None)
            .unwrap()
            .unwrap();
        let mut group = merge();
        let names: Vec<String> = group
            .changes
            .iter()
            .map(|change| change.name.clone())
            .collect();
        journal
            .claim_notes(SCOPE, &names, run.id, NOW_MS, LATER_MS)
            .unwrap();
        group.ledger = Ledger::Applied {
            run_id: run.id,
            owner: SCOPE.to_owned(),
            op: 0,
            edits: vec![LearningEdit {
                target: "memory".to_owned(),
                path: KEPT.to_owned(),
                before: Some(KEPT_BODY.to_owned()),
                after: Some(JOINED_BODY.to_owned()),
                evidence: "[]".to_owned(),
            }],
        };

        journal
            .apply_group(SCOPE, &group, &HashMap::new(), || Ok(()))
            .unwrap();
        let edits = learning.edits(run.id).unwrap();
        assert_eq!((edits.len(), edits[0].op), (1, Some(0)));
        let revert = ChangeGroup {
            changes: vec![change(
                KEPT,
                JOINED_BODY,
                BodyChange::Write(KEPT_BODY.to_owned()),
            )],
            origin: EntryOrigin::Session(SCOPE.to_owned()),
            provenance: Provenance::default(),
            ledger: Ledger::Reverted {
                edits: vec![(run.id, 0)],
                at_ms: LATER_MS,
            },
            now_ms: LATER_MS,
        };
        journal
            .apply_group(SCOPE, &revert, &HashMap::new(), || Ok(()))
            .unwrap();

        assert_eq!(
            learning.edits(run.id).unwrap()[0].reverted_ms,
            Some(LATER_MS)
        );
        assert_eq!(live(&journal, KEPT).as_deref(), Some(KEPT_BODY));
    }

    fn finished_dream() -> FinishedRun {
        FinishedRun {
            outcome: DREAM.to_owned(),
            model: String::new(),
            tokens: 0,
            summary: String::new(),
            dropped: "[]".to_owned(),
            counts: "{}".to_owned(),
            contradicted: "[]".to_owned(),
            through_ms: None,
            edits: Vec::new(),
            transcript: Some(TRANSCRIPT.to_owned()),
        }
    }

    /// A dream that claimed no note, as one writing only the index does,
    /// still read the scope it entered.
    #[test_case(true, SCOPE => false ; "forgotten_after_the_dream_finished")]
    #[test_case(false, SCOPE => false ; "forgotten_while_the_dream_ran")]
    #[test_case(true, OTHER_SCOPE => true ; "forgotten_from_a_scope_it_never_read")]
    fn forget_drops_the_conversation_of_every_dream_that_read_the_scope(
        finished_first: bool,
        read: &str,
    ) -> bool {
        let (root, journal) = journal();
        let learning = LearningStore::open(&StateDir::from_path(root.path().into())).unwrap();
        let run = learning
            .begin(SCOPE, OWNER, NOW_MS, NOW_MS, 0, DREAM, None)
            .unwrap()
            .unwrap();
        journal.enter_dream(run.id, &[read]).unwrap();
        let finish = || {
            learning
                .finish(SCOPE, OWNER, run.id, LATER_MS, &finished_dream())
                .unwrap()
        };

        if finished_first {
            finish();
        }
        journal.forget(SCOPE, KEPT, || Ok(())).unwrap();
        if !finished_first {
            finish();
        }

        learning.transcript(run.id).unwrap().is_some()
    }

    #[test]
    fn a_dream_changes_nothing_once_a_note_of_a_scope_it_read_is_forgotten() {
        let (root, journal) = journal();
        let learning = LearningStore::open(&StateDir::from_path(root.path().into())).unwrap();
        let run = learning
            .begin(SCOPE, OWNER, NOW_MS, NOW_MS, 0, DREAM, None)
            .unwrap()
            .unwrap();
        journal.enter_dream(run.id, &[SCOPE]).unwrap();
        journal
            .claim_notes(SCOPE, &[MERGED.to_owned()], run.id, NOW_MS, LATER_MS)
            .unwrap();
        let mut group = merge();
        group.changes.remove(0);
        group.ledger = Ledger::Applied {
            run_id: run.id,
            owner: OWNER.to_owned(),
            op: 0,
            edits: Vec::new(),
        };

        journal.forget(SCOPE, KEPT, || Ok(())).unwrap();

        assert_eq!(
            journal
                .apply_group(SCOPE, &group, &HashMap::new(), || Ok(()))
                .unwrap(),
            None,
            "{CHANGED_AFTER_FORGET}"
        );
        assert_eq!(live(&journal, MERGED).as_deref(), Some(MERGED_BODY));
    }

    #[test]
    fn a_scope_dreams_once_a_day() {
        let (_root, journal) = journal();

        assert!(journal.take_dream_day(SCOPE, NOW_MS, 0).unwrap());
        assert!(!journal.take_dream_day(SCOPE, LATER_MS, NOW_MS).unwrap());
        assert!(journal.dreamed_since(SCOPE, NOW_MS).unwrap());
        assert!(journal.take_dream_day(SCOPE, LATER_MS, LATER_MS).unwrap());
        assert!(!journal.dreamed_since(SCOPE, LATER_MS + 1).unwrap());
    }

    #[test]
    fn a_stable_verdict_stays_with_its_version_until_the_note_is_forgotten() {
        let (_root, journal) = journal();
        let hash = body_hash(KEPT_BODY);

        journal
            .mark_stable(SCOPE, &[(KEPT.to_owned(), hash)])
            .unwrap();

        assert_eq!(journal.stable(SCOPE).unwrap()[KEPT], hash);
        journal.forget(SCOPE, KEPT, || Ok(())).unwrap();
        assert!(journal.stable(SCOPE).unwrap().is_empty());
    }

    #[test]
    fn a_claim_holds_until_it_lapses() {
        let (root, journal) = journal();
        let learning = LearningStore::open(&StateDir::from_path(root.path().into())).unwrap();
        let [run, other_run] = [KEPT, MERGED].map(|project| {
            learning
                .begin(project, OWNER, NOW_MS, NOW_MS, 0, DREAM, None)
                .unwrap()
                .unwrap()
                .id
        });
        let names = [KEPT.to_owned()];

        assert_eq!(
            journal
                .claim_notes(SCOPE, &names, run, NOW_MS, LATER_MS)
                .unwrap(),
            names
        );
        assert!(
            journal
                .claim_notes(SCOPE, &names, other_run, NOW_MS, LATER_MS)
                .unwrap()
                .is_empty()
        );
        assert!(
            journal
                .claimed(SCOPE, other_run, NOW_MS)
                .unwrap()
                .contains(KEPT)
        );
        assert_eq!(
            journal
                .claim_notes(SCOPE, &names, other_run, LATER_MS, LATER_MS * 2)
                .unwrap(),
            names
        );
        journal.release_claims(other_run).unwrap();
        assert!(journal.claimed(SCOPE, run, NOW_MS).unwrap().is_empty());
    }
}
