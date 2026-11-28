//! What keeps a global memory collection in step between a hub and the nodes
//! linked to it. The note files stay the truth on every machine; these rows
//! only say which version of each note a machine holds or sent.
//!
//! On the hub: the nodes each collection is shared with, the collection's
//! version sequence, the version, text and latest Forget of each note as last
//! synced, the answer to each change a node sent, and the oldest change of
//! each node it still keeps answers for. On a node: the collections it
//! accepted and from which hub, the collections its hubs offer it, the
//! version, text hash and latest applied Forget of each mirrored note, and
//! the changes it has yet to see answered.
//!
//! The journal marks a note of a synced collection that was deleted on
//! purpose, so the sync tells it from a file that went missing, which it
//! restores, and commits the intent of a Forget before it runs it, so a Forget
//! cut short is finished before the sync reads the folder again. Every row a
//! sync write changes is changed in the transaction that records the write.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::memory_collections::Collection;
use crate::memory_journal::{LIVE, MemoryJournal, MemoryJournalError, row_u64};

const ADD_MEMBER_OPERATION: &str = "memory sync add member";
const REMOVE_MEMBER_OPERATION: &str = "memory sync remove member";
const DROP_NODE_OPERATION: &str = "memory sync drop node";
const RECORD_OPERATION: &str = "memory sync record";
const ANSWER_OPERATION: &str = "memory sync record answer";
const FLOOR_OPERATION: &str = "memory sync floor";
const ACCEPT_OPERATION: &str = "memory sync accept";
const LEAVE_OPERATION: &str = "memory sync leave";
const OFFERS_OPERATION: &str = "memory sync offers";
const QUEUE_OPERATION: &str = "memory sync queue";
const FREEZE_OPERATION: &str = "memory sync freeze";
const SETTLE_OPERATION: &str = "memory sync settle";
const DELETED_TABLE: &str = "memory_sync_deleted";
const FORGOTTEN_TABLE: &str = "memory_sync_forgotten";
const LOCAL_SOURCE: &str = "local";
const SIBLING_SOURCE: &str = "sibling";
const HUB_SOURCE: &str = "hub";
const NODE_SOURCE: &str = "node";
const VERSION_FIELD: &str = "synced version";
const ID_FIELD: &str = "sync row id";
const SOURCE_FIELD: &str = "forget source";
/// Holds for a collection `?1` this machine keeps any sync state of: one it
/// accepted from a hub (even one it left since), or one it shares or shared
/// with a node. Deletes and Forgets made while sync pauses still travel once
/// it resumes.
const SYNCED: &str = "(EXISTS (SELECT 1 FROM memory_sync_accepted WHERE collection = ?1) \
     OR EXISTS (SELECT 1 FROM memory_sync_members WHERE collection = ?1) \
     OR EXISTS (SELECT 1 FROM memory_sync_notes WHERE collection = ?1))";
/// Holds while collection `?1` is accepted from hub `?2` and not left.
const ACCEPTED_FROM: &str = "EXISTS (SELECT 1 FROM memory_sync_accepted \
     WHERE collection = ?1 AND hub = ?2 AND active = 1)";
/// A mirror row of `(?1, ?2)` at version `?3` with text hash `?4`; a version
/// never goes back.
const MIRROR_UPSERT: &str = "INSERT INTO memory_sync_mirror (collection, name, version, hash) \
     VALUES (?1, ?2, ?3, ?4) ON CONFLICT(collection, name) \
     DO UPDATE SET version = excluded.version, hash = excluded.hash \
     WHERE memory_sync_mirror.version IS NULL OR excluded.version >= memory_sync_mirror.version";
const NEXT_VERSION: &str = "INSERT INTO memory_sync_heads (collection, version) VALUES (?1, 1) \
     ON CONFLICT(collection) DO UPDATE SET version = version + 1 RETURNING version";

/// Part of schema 62.
pub(crate) const TABLES: &str = r#"
CREATE TABLE memory_sync_members (
    epoch      INTEGER PRIMARY KEY AUTOINCREMENT,
    collection TEXT NOT NULL,
    node       TEXT NOT NULL,
    UNIQUE(collection, node)
) STRICT;
CREATE TABLE memory_sync_heads (
    collection TEXT PRIMARY KEY,
    version    INTEGER NOT NULL CHECK(version >= 0)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_notes (
    collection TEXT NOT NULL,
    name       TEXT NOT NULL,
    version    INTEGER NOT NULL CHECK(version >= 0),
    body       TEXT,
    hash       BLOB CHECK(length(hash) = 32),
    erased     INTEGER CHECK(erased <= version),
    PRIMARY KEY(collection, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_applied (
    node            TEXT NOT NULL,
    op              INTEGER NOT NULL,
    digest          BLOB NOT NULL CHECK(length(digest) = 32),
    version         INTEGER,
    sibling         TEXT,
    sibling_version INTEGER CHECK((sibling IS NULL) = (sibling_version IS NULL)),
    PRIMARY KEY(node, op)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_floors (
    node  TEXT PRIMARY KEY,
    floor INTEGER NOT NULL CHECK(floor >= 0)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_accepted (
    collection  TEXT PRIMARY KEY,
    hub         TEXT NOT NULL,
    accepted_ms INTEGER NOT NULL,
    active      INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0, 1)),
    generation  INTEGER NOT NULL DEFAULT 1 CHECK(generation >= 1)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_offers (
    hub        TEXT NOT NULL,
    collection TEXT NOT NULL,
    PRIMARY KEY(hub, collection)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_mirror (
    collection TEXT NOT NULL,
    name       TEXT NOT NULL,
    version    INTEGER CHECK(version >= 0),
    hash       BLOB CHECK(length(hash) = 32),
    erased     INTEGER CHECK(erased >= 0),
    PRIMARY KEY(collection, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_outbox (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    collection TEXT NOT NULL,
    name       TEXT NOT NULL,
    base       INTEGER,
    body       TEXT,
    hash       BLOB CHECK(length(hash) = 32),
    forget     INTEGER NOT NULL DEFAULT 0 CHECK(forget IN (0, 1)),
    sent       INTEGER NOT NULL DEFAULT 0 CHECK(sent IN (0, 1))
) STRICT;
CREATE INDEX memory_sync_outbox_by_name ON memory_sync_outbox(collection, name, id);
CREATE TABLE memory_sync_deleted (
    scope TEXT NOT NULL,
    name  TEXT NOT NULL,
    PRIMARY KEY(scope, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_forgotten (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    scope     TEXT NOT NULL,
    folder    TEXT,
    name      TEXT NOT NULL,
    source    TEXT NOT NULL CHECK(source IN ('local', 'sibling', 'hub', 'node')),
    peer      TEXT CHECK((source IN ('local', 'sibling')) = (peer IS NULL)),
    op        INTEGER,
    digest    BLOB CHECK(length(digest) = 32),
    version   INTEGER,
    authority INTEGER
) STRICT;
CREATE INDEX memory_sync_forgotten_by_name ON memory_sync_forgotten(scope, name);
"#;

/// One note as the hub last synced it: `body` is `None` for a tombstone or a
/// note forgotten at `version`. `erased` is the version of its latest
/// Forget: every version up to it is gone everywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedNote {
    pub name: String,
    pub version: u64,
    pub body: Option<String>,
    pub erased: Option<u64>,
}

/// [`SyncedNote`] without its text, as a manifest is answered from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteMeta {
    pub name: String,
    pub version: u64,
    pub hash: Option<[u8; 32]>,
    pub erased: Option<u64>,
}

impl NoteMeta {
    /// Whether this version holds text, neither a tombstone nor a Forget.
    pub fn live(&self) -> bool {
        self.hash.is_some()
    }

    /// Whether this version is the note's Forget rather than a tombstone.
    pub fn forgotten(&self) -> bool {
        self.erased == Some(self.version)
    }
}

/// A change a node queued: an edit, or a delete when `body` is `None`, made
/// over version `base`, or a Forget of what it held at `base`. `hash` is the
/// hash of the edit's text as the journal keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub id: u64,
    pub name: String,
    pub base: Option<u64>,
    pub body: Option<String>,
    pub hash: Option<[u8; 32]>,
    pub forget: bool,
}

/// The hub a node accepted a collection from, and which acceptance of it
/// this is: accepting it again, after leaving it or from another hub,
/// takes the next generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acceptance {
    pub hub: String,
    pub generation: u64,
}

/// What a change a node collects was read from, which must still stand
/// when it is queued: the acceptance it was collected under, and for an
/// edit the journal entry `seq` of `scope` its text matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collected<'a> {
    pub acceptance: &'a Acceptance,
    pub scope: &'a str,
    pub seq: Option<u64>,
}

/// A queued change without its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub id: u64,
    pub name: String,
    pub hash: Option<[u8; 32]>,
    pub forget: bool,
    pub sent: bool,
}

/// What a node mirrors of one note: the hub version it holds, the hash of
/// that version's text (or of its own edit the hub kept as a conflict
/// sibling), and the newest hub Forget of the name it applied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mirrored {
    pub version: Option<u64>,
    pub hash: Option<[u8; 32]>,
    pub erased: Option<u64>,
}

/// Change `op` of node `node`, whose frame hashes to `digest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedOp {
    pub node: String,
    pub op: u64,
    pub digest: [u8; 32],
}

/// The note a change made beside the one it named, as a conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sibling {
    pub name: String,
    pub version: u64,
}

/// The hub's answer to a change: the version it gave the change's note, and
/// the conflict sibling it made instead, if it did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub version: Option<u64>,
    pub sibling: Option<Sibling>,
}

/// An answer the hub keeps for a change, with the digest of its frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub digest: [u8; 32],
    pub answer: Answer,
}

/// Whether a machine joined a collection's sync, or why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Membership {
    Changed,
    Unchanged,
    /// The machine holds the collection in the other role: it shares one it
    /// accepted, or accepts one it shares.
    OtherRole,
}

/// Who asked for a Forget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Erasure {
    /// Someone on this machine: a hub erases its row, a node queues the
    /// Forget for its hub.
    Local,
    /// A node's Forget of a note whose edit the hub kept as conflict
    /// sibling `version`: it covers that version here, never a newer one.
    Sibling { version: u64 },
    /// Hub `hub`, which erased every version up to `version`.
    FromHub { hub: String, version: u64 },
    /// A node, whose change `op` it is, made over version `base`.
    FromNode { op: AppliedOp, base: u64 },
}

impl Erasure {
    fn source(&self) -> &'static str {
        match self {
            Self::Local => LOCAL_SOURCE,
            Self::Sibling { .. } => SIBLING_SOURCE,
            Self::FromHub { .. } => HUB_SOURCE,
            Self::FromNode { .. } => NODE_SOURCE,
        }
    }
}

/// A Forget whose intent is committed and that has not run yet: who asked
/// for it, and the authority it was asked under, which must still stand
/// when it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub id: u64,
    pub name: String,
    pub erasure: Erasure,
    /// The folder outside the state directory the note's file lives in, as
    /// `[memory] global_dir` keeps it, `None` for the collection's folder in
    /// the state directory: only a store of the same folder finishes it.
    pub folder: Option<String>,
    /// The generation of the acceptance a hub's Forget came under, or the
    /// epoch of the membership a node's came under.
    authority: Option<u64>,
}

/// What a Forget does to the note here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Erasing {
    /// Its file and every version and summary that read it go.
    Erase,
    /// The note here is not the one the Forget erased: only the sync rows
    /// record the Forget.
    Record,
    /// Nothing happens now.
    Refuse,
}

/// The sync rows a note write changes, checked and written in the
/// transaction that records the write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncLedger {
    /// Node: it holds `hub`'s version `version` of note `name`, whose text
    /// hashes to `hash`, `None` for a tombstone. `restore` writes again a
    /// version held already whose file went missing. `erased` is the hub's
    /// latest Forget of the name at that version, which this node must have
    /// applied first.
    Mirror {
        collection: String,
        hub: String,
        name: String,
        version: u64,
        hash: Option<[u8; 32]>,
        restore: bool,
        erased: Option<u64>,
    },
    /// Hub: note `name` takes the collection's next version with `body`,
    /// a tombstone when `None`, provided its row still stands at `seen`.
    /// `op` is the node change this answers; `sibling` when the note is the
    /// conflict sibling that change made. Text read from the hub's own file,
    /// with no `op`, must still be the note's live journal entry, so a
    /// Forget since the read leaves nothing to record.
    Note {
        collection: String,
        name: String,
        body: Option<String>,
        hash: Option<[u8; 32]>,
        seen: Option<u64>,
        op: Option<AppliedOp>,
        sibling: bool,
    },
    /// Hub: note `name`'s file comes back while its row stays live at
    /// `version`.
    Restore {
        collection: String,
        name: String,
        version: u64,
    },
}

/// How a node settles a change the hub answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settle {
    Taken(Answer),
    Dropped,
}

/// Marks note `name` of `scope` as deleted on purpose, when `scope` is a
/// collection this machine syncs.
pub(crate) fn mark_deleted(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
) -> Result<(), MemoryJournalError> {
    let Some(collection) = Collection::from_scope(scope) else {
        return Ok(());
    };
    transaction.execute(
        &format!(
            "INSERT INTO {DELETED_TABLE} (scope, name) SELECT ?2, ?3 WHERE {SYNCED} \
             ON CONFLICT(scope, name) DO NOTHING"
        ),
        params![collection.as_str(), scope, name],
    )?;
    Ok(())
}

/// Drops the deleted mark of note `name`, which a new version of it ends.
pub(crate) fn unmark_deleted(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
) -> Result<(), MemoryJournalError> {
    transaction.execute(
        "DELETE FROM memory_sync_deleted WHERE scope = ?1 AND name = ?2",
        params![scope, name],
    )?;
    Ok(())
}

/// Commits the intent of the Forget of note `name` of `scope`, whose file
/// lives in `folder`, that `erasure` asks for, when `scope` is a collection
/// this machine syncs, with the authority it comes under: a hub's only
/// while this node accepts the collection from it, a node's only while it
/// is a member. `None` when no intent was written.
pub(crate) fn intend(
    transaction: &Transaction<'_>,
    scope: &str,
    folder: Option<&str>,
    name: &str,
    erasure: &Erasure,
) -> Result<Option<Intent>, MemoryJournalError> {
    let Some(collection) = Collection::from_scope(scope) else {
        return Ok(None);
    };
    let collection = collection.as_str();
    let (peer, op, digest, version, authority) = match erasure {
        Erasure::Local => (None, None, None, None, format!("SELECT NULL AS authority WHERE {SYNCED}")),
        Erasure::Sibling { version } => (
            None,
            None,
            None,
            Some(sql_u64(*version)?),
            format!("SELECT NULL AS authority WHERE {SYNCED}"),
        ),
        Erasure::FromHub { hub, version } => (
            Some(hub.as_str()),
            None,
            None,
            Some(sql_u64(*version)?),
            "SELECT generation AS authority FROM memory_sync_accepted \
             WHERE collection = ?1 AND hub = ?4 AND active = 1"
                .to_owned(),
        ),
        Erasure::FromNode { op: applied, base } => (
            Some(applied.node.as_str()),
            Some(sql_u64(applied.op)?),
            Some(applied.digest),
            Some(sql_u64(*base)?),
            "SELECT epoch AS authority FROM memory_sync_members WHERE collection = ?1 AND node = ?4"
                .to_owned(),
        ),
    };
    let intended = transaction
        .query_row(
            &format!(
                "INSERT INTO memory_sync_forgotten \
                 (scope, folder, name, source, peer, op, digest, version, authority) \
                 SELECT ?2, ?9, ?3, ?5, ?4, ?6, ?7, ?8, authority FROM ({authority}) \
                 RETURNING id, authority"
            ),
            params![
                collection,
                scope,
                name,
                peer,
                erasure.source(),
                op,
                digest,
                version,
                folder
            ],
            |row| Ok((row.get::<_, i64>(0)?, optional_u64(row, 1))),
        )
        .optional()?;
    let Some((id, authority)) = intended else {
        return Ok(None);
    };
    Ok(Some(Intent {
        id: row_id(id)?,
        name: name.to_owned(),
        erasure: erasure.clone(),
        folder: folder.map(str::to_owned),
        authority: authority?,
    }))
}

/// Takes intent `intent` to run it: false when another finished it first.
pub(crate) fn claim(
    transaction: &Transaction<'_>,
    intent: &Intent,
) -> Result<bool, MemoryJournalError> {
    Ok(transaction.execute(
        "DELETE FROM memory_sync_forgotten WHERE id = ?1",
        [sql_u64(intent.id)?],
    )? > 0)
}

/// What the Forget of note `name` of `scope` does here, decided in the
/// transaction that runs it: `intent` is the one it claimed, `None` for a
/// Forget on this machine of a collection it does not sync.
pub(crate) fn erasing(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
    intent: Option<&Intent>,
) -> Result<Erasing, MemoryJournalError> {
    let (Some(collection), Some(intent)) = (Collection::from_scope(scope), intent) else {
        return Ok(Erasing::Erase);
    };
    let collection = collection.as_str();
    let authority = intent.authority.map(sql_u64).transpose()?;
    match &intent.erasure {
        Erasure::Local => Ok(Erasing::Erase),
        Erasure::Sibling { version } => {
            let mirror = mirror_row(transaction, collection, name)?.unwrap_or_default();
            let live: Option<Option<[u8; 32]>> = transaction
                .query_row(
                    &format!(
                        "SELECT hash FROM memory_entries WHERE scope = ?1 AND name = ?2 AND {LIVE}"
                    ),
                    params![scope, name],
                    |row| row.get(0),
                )
                .optional()?;
            let answered = mirror.version.is_some_and(|held| held <= *version)
                && live.is_none_or(|hash| hash == mirror.hash);
            Ok(match answered {
                true => Erasing::Erase,
                false => Erasing::Record,
            })
        }
        Erasure::FromNode { op, base } => {
            let member = transaction
                .query_row(
                    "SELECT 1 FROM memory_sync_members \
                     WHERE collection = ?1 AND node = ?2 AND epoch IS ?3",
                    params![collection, op.node, authority],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !member || receipt(transaction, op)?.is_some() {
                return Ok(Erasing::Refuse);
            }
            let erased = note_meta(transaction, collection, name)?.and_then(|row| row.erased);
            Ok(match erased.is_some_and(|erased| erased >= *base) {
                true => Erasing::Record,
                false => Erasing::Erase,
            })
        }
        Erasure::FromHub { hub, version } => {
            let waits: bool = transaction.query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM memory_sync_accepted WHERE collection = ?1 \
                    AND hub = ?2 AND active = 1 AND generation IS ?5) \
                 OR EXISTS (SELECT 1 FROM memory_sync_outbox WHERE collection = ?1 \
                    AND name = ?3 AND (forget = 1 OR sent = 1)) \
                 OR EXISTS (SELECT 1 FROM memory_sync_forgotten WHERE scope = ?4 AND name = ?3)",
                params![collection, hub, name, scope, authority],
                |row| row.get(0),
            )?;
            if waits {
                return Ok(Erasing::Refuse);
            }
            let mirror = mirror_row(transaction, collection, name)?.unwrap_or_default();
            if mirror.erased.is_some_and(|erased| erased >= *version) {
                return Ok(Erasing::Refuse);
            }
            Ok(match mirror.version {
                Some(held) if held < *version => Erasing::Erase,
                _ => Erasing::Record,
            })
        }
    }
}

/// The sync side of a Forget `erasing` decided, in its transaction: the
/// rows change as `intent` asks. Answers the hub version the erasure took,
/// on the hub, and a node's Forget of a version erased already gets the
/// latest erasure as its answer.
pub(crate) fn erased(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
    intent: Option<&Intent>,
    erasing: Erasing,
) -> Result<Option<u64>, MemoryJournalError> {
    let Some(collection) = Collection::from_scope(scope) else {
        return Ok(None);
    };
    let collection = collection.as_str();
    let erasure = intent.map_or(&Erasure::Local, |intent| &intent.erasure);
    match (erasure, erasing) {
        (_, Erasing::Refuse) | (Erasure::Sibling { .. }, Erasing::Record) => Ok(None),
        (Erasure::Local | Erasure::Sibling { .. }, _) => {
            transaction.execute(
                "DELETE FROM memory_sync_outbox WHERE collection = ?1 AND name = ?2 \
                 AND sent = 0 AND forget = 0",
                params![collection, name],
            )?;
            transaction.execute(
                "INSERT INTO memory_sync_outbox (collection, name, base, forget) \
                 SELECT ?1, ?2, (SELECT version FROM memory_sync_mirror \
                    WHERE collection = ?1 AND name = ?2), 1 \
                 WHERE EXISTS (SELECT 1 FROM memory_sync_accepted WHERE collection = ?1) \
                 AND NOT EXISTS (SELECT 1 FROM memory_sync_outbox WHERE collection = ?1 \
                    AND name = ?2 AND forget = 1 AND sent = 0)",
                params![collection, name],
            )?;
            erase_note(transaction, collection, name)
        }
        (Erasure::FromNode { op, .. }, erasing) => {
            let version = match erasing {
                Erasing::Erase => erase_note(transaction, collection, name)?,
                _ => note_meta(transaction, collection, name)?.and_then(|row| row.erased),
            };
            insert_receipt(
                transaction,
                op,
                &Answer {
                    version,
                    sibling: None,
                },
            )?;
            Ok(version)
        }
        (Erasure::FromHub { version, .. }, Erasing::Erase) => {
            transaction.execute(
                "DELETE FROM memory_sync_outbox WHERE collection = ?1 AND name = ?2 \
                 AND sent = 0 AND forget = 0",
                params![collection, name],
            )?;
            transaction.execute(
                "INSERT INTO memory_sync_mirror (collection, name, version, erased) \
                 VALUES (?1, ?2, ?3, ?3) ON CONFLICT(collection, name) DO UPDATE SET \
                 version = max(coalesce(version, 0), excluded.version), hash = NULL, \
                 erased = excluded.erased",
                params![collection, name, sql_u64(*version)?],
            )?;
            Ok(None)
        }
        (Erasure::FromHub { version, .. }, _) => {
            transaction.execute(
                "INSERT INTO memory_sync_mirror (collection, name, erased) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(collection, name) DO UPDATE SET erased = excluded.erased",
                params![collection, name, sql_u64(*version)?],
            )?;
            transaction.execute(
                "UPDATE memory_sync_outbox SET base = ?3 WHERE collection = ?1 AND name = ?2 \
                 AND sent = 0 AND forget = 0 AND base IS NULL",
                params![collection, name, sql_u64(*version)?],
            )?;
            Ok(None)
        }
    }
}

/// Erases the hub's row of note `name` at the collection's next version,
/// unless it is forgotten already or the hub keeps none. Answers the
/// version of its latest Forget.
fn erase_note(
    transaction: &Transaction<'_>,
    collection: &str,
    name: &str,
) -> Result<Option<u64>, MemoryJournalError> {
    let Some(row) = note_meta(transaction, collection, name)? else {
        return Ok(None);
    };
    if row.forgotten() {
        return Ok(row.erased);
    }
    let next = next_version(transaction, collection)?;
    transaction.execute(
        "UPDATE memory_sync_notes SET version = ?3, body = NULL, hash = NULL, erased = ?3 \
         WHERE collection = ?1 AND name = ?2",
        params![collection, name, sql_u64(next)?],
    )?;
    Ok(Some(next))
}

/// Whether `ledger`'s preconditions hold in `transaction`.
pub(crate) fn ledger_holds(
    transaction: &Transaction<'_>,
    scope: &str,
    ledger: &SyncLedger,
) -> Result<bool, MemoryJournalError> {
    match ledger {
        SyncLedger::Mirror {
            collection,
            hub,
            name,
            version,
            restore,
            erased: required,
            ..
        } => {
            let free: bool = transaction.query_row(
                &format!(
                    "SELECT {ACCEPTED_FROM} \
                     AND NOT EXISTS (SELECT 1 FROM memory_sync_outbox WHERE collection = ?1 \
                        AND name = ?3 AND (forget = 1 OR sent = 1)) \
                     AND NOT EXISTS (SELECT 1 FROM memory_sync_forgotten \
                        WHERE scope = ?4 AND name = ?3) \
                     AND (?5 = 0 OR NOT EXISTS (SELECT 1 FROM memory_sync_deleted \
                        WHERE scope = ?4 AND name = ?3))"
                ),
                params![collection, hub, name, scope, restore],
                |row| row.get(0),
            )?;
            let mirror = mirror_row(transaction, collection, name)?.unwrap_or_default();
            let newer = match mirror.version {
                Some(held) => held < *version || (*restore && held == *version),
                None => true,
            };
            let erasure_applied = required
                .is_none_or(|required| mirror.erased.is_some_and(|applied| applied >= required));
            Ok(free
                && newer
                && erasure_applied
                && mirror.erased.is_none_or(|erased| erased < *version))
        }
        SyncLedger::Note {
            collection,
            name,
            body,
            hash,
            seen,
            op,
            ..
        } => {
            if let Some(op) = op
                && (!is_member(transaction, collection, &op.node)?
                    || receipt(transaction, op)?.is_some())
            {
                return Ok(false);
            }
            if op.is_none()
                && body.is_some()
                && !live_with(transaction, scope, name, hash.as_ref())?
            {
                return Ok(false);
            }
            Ok(!marked(transaction, FORGOTTEN_TABLE, scope, name)?
                && note_meta(transaction, collection, name)?.map(|row| row.version) == *seen)
        }
        SyncLedger::Restore {
            collection,
            name,
            version,
        } => Ok(!marked(transaction, FORGOTTEN_TABLE, scope, name)?
            && !marked(transaction, DELETED_TABLE, scope, name)?
            && note_meta(transaction, collection, name)?
                .is_some_and(|row| row.version == *version && row.live())),
    }
}

/// Writes `ledger`'s rows in `transaction`.
pub(crate) fn write_ledger(
    transaction: &Transaction<'_>,
    ledger: &SyncLedger,
) -> Result<(), MemoryJournalError> {
    match ledger {
        SyncLedger::Mirror {
            collection,
            name,
            version,
            hash,
            ..
        } => {
            transaction.execute(
                MIRROR_UPSERT,
                params![collection, name, sql_u64(*version)?, hash],
            )?;
        }
        SyncLedger::Note {
            collection,
            name,
            body,
            hash,
            op,
            sibling,
            ..
        } => {
            let next = next_version(transaction, collection)?;
            transaction.execute(
                "INSERT INTO memory_sync_notes (collection, name, version, body, hash) \
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(collection, name) \
                 DO UPDATE SET version = excluded.version, body = excluded.body, \
                 hash = excluded.hash",
                params![collection, name, sql_u64(next)?, body, hash],
            )?;
            if let Some(op) = op {
                let answer = match sibling {
                    true => Answer {
                        version: None,
                        sibling: Some(Sibling {
                            name: name.clone(),
                            version: next,
                        }),
                    },
                    false => Answer {
                        version: Some(next),
                        sibling: None,
                    },
                };
                insert_receipt(transaction, op, &answer)?;
            }
        }
        SyncLedger::Restore { .. } => {}
    }
    Ok(())
}

/// Whether note `name` of `scope` holds a mark in `table`.
fn marked(
    connection: &Connection,
    table: &str,
    scope: &str,
    name: &str,
) -> Result<bool, MemoryJournalError> {
    Ok(connection
        .query_row(
            &format!("SELECT 1 FROM {table} WHERE scope = ?1 AND name = ?2"),
            params![scope, name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether note `name` of `scope`'s live journal entry has text hashing to
/// `hash`: none does once a Forget blanked the note.
fn live_with(
    connection: &Connection,
    scope: &str,
    name: &str,
    hash: Option<&[u8; 32]>,
) -> Result<bool, MemoryJournalError> {
    Ok(connection
        .query_row(
            &format!(
                "SELECT 1 FROM memory_entries WHERE scope = ?1 AND name = ?2 AND hash IS ?3 \
                 AND {LIVE}"
            ),
            params![scope, name, hash],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn is_member(
    connection: &Connection,
    collection: &str,
    node: &str,
) -> Result<bool, MemoryJournalError> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM memory_sync_members WHERE collection = ?1 AND node = ?2",
            params![collection, node],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn next_version(
    transaction: &Transaction<'_>,
    collection: &str,
) -> Result<u64, MemoryJournalError> {
    transaction.query_row_and_then(NEXT_VERSION, [collection], |row| {
        row_u64(row, 0, VERSION_FIELD)
    })
}

fn note_meta(
    connection: &Connection,
    collection: &str,
    name: &str,
) -> Result<Option<NoteMeta>, MemoryJournalError> {
    connection
        .query_row(
            "SELECT name, version, hash, erased FROM memory_sync_notes \
             WHERE collection = ?1 AND name = ?2",
            params![collection, name],
            |row| Ok(meta(row)),
        )
        .optional()?
        .transpose()
}

fn mirror_row(
    connection: &Connection,
    collection: &str,
    name: &str,
) -> Result<Option<Mirrored>, MemoryJournalError> {
    connection
        .query_row(
            "SELECT version, hash, erased FROM memory_sync_mirror \
             WHERE collection = ?1 AND name = ?2",
            params![collection, name],
            |row| Ok(mirrored(row, 0)),
        )
        .optional()?
        .transpose()
}

fn receipt(connection: &Connection, op: &AppliedOp) -> Result<Option<Receipt>, MemoryJournalError> {
    connection
        .query_row(
            "SELECT digest, version, sibling, sibling_version FROM memory_sync_applied \
             WHERE node = ?1 AND op = ?2",
            params![op.node, sql_u64(op.op)?],
            |row| {
                Ok((|| {
                    let sibling = match (row.get::<_, Option<String>>(2)?, optional_u64(row, 3)?) {
                        (Some(name), Some(version)) => Some(Sibling { name, version }),
                        _ => None,
                    };
                    Ok(Receipt {
                        digest: row.get(0)?,
                        answer: Answer {
                            version: optional_u64(row, 1)?,
                            sibling,
                        },
                    })
                })())
            },
        )
        .optional()?
        .transpose()
}

fn insert_receipt(
    transaction: &Transaction<'_>,
    op: &AppliedOp,
    answer: &Answer,
) -> Result<(), MemoryJournalError> {
    let sibling = answer.sibling.as_ref();
    transaction.execute(
        "INSERT INTO memory_sync_applied (node, op, digest, version, sibling, sibling_version) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(node, op) DO NOTHING",
        params![
            op.node,
            sql_u64(op.op)?,
            op.digest,
            answer.version.map(sql_u64).transpose()?,
            sibling.map(|sibling| sibling.name.as_str()),
            sibling
                .map(|sibling| sql_u64(sibling.version))
                .transpose()?
        ],
    )?;
    Ok(())
}

fn sql_u64(value: u64) -> Result<i64, MemoryJournalError> {
    i64::try_from(value).map_err(|_| MemoryJournalError::Invalid {
        field: VERSION_FIELD,
        value: value.to_string(),
    })
}

fn optional_u64(row: &rusqlite::Row<'_>, index: usize) -> Result<Option<u64>, MemoryJournalError> {
    let value: Option<i64> = row.get(index)?;
    value
        .map(|value| {
            u64::try_from(value).map_err(|_| MemoryJournalError::Invalid {
                field: VERSION_FIELD,
                value: value.to_string(),
            })
        })
        .transpose()
}

fn row_id(value: i64) -> Result<u64, MemoryJournalError> {
    u64::try_from(value).map_err(|_| MemoryJournalError::Invalid {
        field: ID_FIELD,
        value: value.to_string(),
    })
}

impl MemoryJournal {
    /// The nodes collection `collection` is shared with.
    pub fn sync_members(&self, collection: &str) -> Result<BTreeSet<String>, MemoryJournalError> {
        self.sync_rows(
            "SELECT node FROM memory_sync_members WHERE collection = ?1",
            [collection],
            |row| Ok(row.get(0)?),
        )
    }

    /// Every collection shared with at least one node, by name, with its
    /// members.
    pub fn sync_shared(&self) -> Result<Vec<(String, String)>, MemoryJournalError> {
        self.sync_rows(
            "SELECT collection, node FROM memory_sync_members ORDER BY collection, node",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// The collections shared with node `node`.
    pub fn sync_memberships(&self, node: &str) -> Result<BTreeSet<String>, MemoryJournalError> {
        self.sync_rows(
            "SELECT collection FROM memory_sync_members WHERE node = ?1",
            [node],
            |row| Ok(row.get(0)?),
        )
    }

    /// The epoch of `node`'s membership of `collection`, which a new one
    /// after it ended never shares. `None` while it is no member.
    pub fn member_epoch(
        &self,
        collection: &str,
        node: &str,
    ) -> Result<Option<u64>, MemoryJournalError> {
        self.connection()
            .query_row(
                "SELECT epoch FROM memory_sync_members WHERE collection = ?1 AND node = ?2",
                params![collection, node],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .map(row_id)
            .transpose()
    }

    /// Shares `collection` with `node`, unless this machine accepted it
    /// from a hub.
    pub fn add_sync_member(
        &self,
        collection: &str,
        node: &str,
    ) -> Result<Membership, MemoryJournalError> {
        let transaction = self.begin_write(ADD_MEMBER_OPERATION)?;
        let accepted = transaction
            .query_row(
                "SELECT 1 FROM memory_sync_accepted WHERE collection = ?1 AND active = 1",
                [collection],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if accepted {
            return Ok(Membership::OtherRole);
        }
        let added = transaction.execute(
            "INSERT INTO memory_sync_members (collection, node) VALUES (?1, ?2) \
             ON CONFLICT(collection, node) DO NOTHING",
            params![collection, node],
        )?;
        transaction.commit()?;
        Ok(match added {
            0 => Membership::Unchanged,
            _ => Membership::Changed,
        })
    }

    /// Stops sharing `collection` with `node`. False when it was not shared.
    pub fn remove_sync_member(
        &self,
        collection: &str,
        node: &str,
    ) -> Result<bool, MemoryJournalError> {
        Ok(self.write_one(
            REMOVE_MEMBER_OPERATION,
            "DELETE FROM memory_sync_members WHERE collection = ?1 AND node = ?2",
            params![collection, node],
        )? > 0)
    }

    /// Drops every membership of `node`, the answers kept for its changes
    /// and their floor, as its revocation does.
    pub fn drop_sync_node(&self, node: &str) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(DROP_NODE_OPERATION)?;
        for table in [
            "memory_sync_members",
            "memory_sync_applied",
            "memory_sync_floors",
        ] {
            transaction.execute(&format!("DELETE FROM {table} WHERE node = ?1"), [node])?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Every note of `collection` the hub synced with a version above
    /// `after`, oldest first, without its text.
    pub fn synced_meta(
        &self,
        collection: &str,
        after: u64,
    ) -> Result<Vec<NoteMeta>, MemoryJournalError> {
        self.sync_rows(
            "SELECT name, version, hash, erased FROM memory_sync_notes \
             WHERE collection = ?1 AND version > ?2 ORDER BY version",
            params![collection, sql_u64(after)?],
            meta,
        )
    }

    /// What the hub synced of note `name` of `collection`, without its
    /// text.
    pub fn synced_meta_of(
        &self,
        collection: &str,
        name: &str,
    ) -> Result<Option<NoteMeta>, MemoryJournalError> {
        note_meta(self.connection(), collection, name)
    }

    pub fn synced_note(
        &self,
        collection: &str,
        name: &str,
    ) -> Result<Option<SyncedNote>, MemoryJournalError> {
        self.connection()
            .query_row(
                "SELECT name, version, body, erased FROM memory_sync_notes \
                 WHERE collection = ?1 AND name = ?2",
                params![collection, name],
                |row| {
                    Ok((|| {
                        Ok(SyncedNote {
                            name: row.get(0)?,
                            version: row_u64(row, 1, VERSION_FIELD)?,
                            body: row.get(2)?,
                            erased: optional_u64(row, 3)?,
                        })
                    })())
                },
            )
            .optional()?
            .transpose()
    }

    /// The newest version of `collection`, 0 before its first.
    pub fn sync_head(&self, collection: &str) -> Result<u64, MemoryJournalError> {
        self.connection().query_row_and_then(
            "SELECT coalesce((SELECT version FROM memory_sync_heads WHERE collection = ?1), 0)",
            [collection],
            |row| row_u64(row, 0, VERSION_FIELD),
        )
    }

    /// Writes `ledger`'s rows of `scope` when its preconditions hold, for a
    /// change that touches no file. False, and nothing written, when they
    /// do not.
    pub fn record_sync(
        &self,
        scope: &str,
        ledger: &SyncLedger,
    ) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(RECORD_OPERATION)?;
        if !ledger_holds(&transaction, scope, ledger)? {
            return Ok(false);
        }
        write_ledger(&transaction, ledger)?;
        transaction.commit()?;
        Ok(true)
    }

    /// The answer kept for change `op` of `node`, whatever its digest.
    pub fn receipt(&self, node: &str, op: u64) -> Result<Option<Receipt>, MemoryJournalError> {
        receipt(
            self.connection(),
            &AppliedOp {
                node: node.to_owned(),
                op,
                digest: [0; 32],
            },
        )
    }

    /// Keeps `answer` for change `op`, which wrote nothing, while `op`'s
    /// node is a member of `collection`. False when it is not.
    pub fn record_answer(
        &self,
        collection: &str,
        op: &AppliedOp,
        answer: &Answer,
    ) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(ANSWER_OPERATION)?;
        if !is_member(&transaction, collection, &op.node)? {
            return Ok(false);
        }
        insert_receipt(&transaction, op, answer)?;
        transaction.commit()?;
        Ok(true)
    }

    /// Raises `node`'s floor to `low`, the oldest change it still waits on,
    /// drops the answers below it, and answers the floor: a change below it
    /// can no longer be told from a new one.
    pub fn advance_floor(&self, node: &str, low: u64) -> Result<u64, MemoryJournalError> {
        let transaction = self.begin_write(FLOOR_OPERATION)?;
        let floor = transaction.query_row_and_then(
            "INSERT INTO memory_sync_floors (node, floor) VALUES (?1, ?2) \
             ON CONFLICT(node) DO UPDATE SET floor = max(floor, excluded.floor) RETURNING floor",
            params![node, sql_u64(low)?],
            |row| row_u64(row, 0, ID_FIELD),
        )?;
        transaction.execute(
            "DELETE FROM memory_sync_applied WHERE node = ?1 AND op < ?2",
            params![node, sql_u64(floor)?],
        )?;
        transaction.commit()?;
        Ok(floor)
    }

    /// Accepts `collection` from hub `hub`. Accepting it from another hub
    /// than before drops what this node mirrored and queued of the old one;
    /// accepting it again from the same hub keeps the changes it sent under
    /// their numbers, whose answers the hub kept, and numbers anew those it
    /// never sent, as the hub may have let go of answers below them
    /// meanwhile. Each new acceptance takes the next generation. Refused
    /// while this machine shares the collection itself.
    pub fn accept_collection(
        &self,
        collection: &str,
        hub: &str,
        now_ms: i64,
    ) -> Result<Membership, MemoryJournalError> {
        let transaction = self.begin_write(ACCEPT_OPERATION)?;
        let shared = transaction
            .query_row(
                "SELECT 1 FROM memory_sync_members WHERE collection = ?1",
                [collection],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if shared {
            return Ok(Membership::OtherRole);
        }
        let before: Option<(String, bool)> = transaction
            .query_row(
                "SELECT hub, active FROM memory_sync_accepted WHERE collection = ?1",
                [collection],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let membership = match &before {
            Some((before, true)) if before == hub => Membership::Unchanged,
            _ => Membership::Changed,
        };
        match &before {
            Some((before, _)) if before != hub => {
                for table in ["memory_sync_mirror", "memory_sync_outbox"] {
                    transaction.execute(
                        &format!("DELETE FROM {table} WHERE collection = ?1"),
                        [collection],
                    )?;
                }
            }
            Some((_, false)) => {
                let last: i64 = transaction.query_row(
                    "SELECT coalesce(max(id), 0) FROM memory_sync_outbox WHERE collection = ?1",
                    [collection],
                    |row| row.get(0),
                )?;
                transaction.execute(
                    "INSERT INTO memory_sync_outbox (collection, name, base, body, hash, forget) \
                     SELECT collection, name, base, body, hash, forget FROM memory_sync_outbox \
                     WHERE collection = ?1 AND sent = 0 ORDER BY id",
                    [collection],
                )?;
                transaction.execute(
                    "DELETE FROM memory_sync_outbox WHERE collection = ?1 AND id <= ?2 \
                     AND sent = 0",
                    params![collection, last],
                )?;
            }
            _ => {}
        }
        transaction.execute(
            "INSERT INTO memory_sync_accepted (collection, hub, accepted_ms, active) \
             VALUES (?1, ?2, ?3, 1) ON CONFLICT(collection) DO UPDATE SET hub = excluded.hub, \
             accepted_ms = excluded.accepted_ms, active = 1, \
             generation = generation + ?4",
            params![
                collection,
                hub,
                now_ms,
                i64::from(membership == Membership::Changed)
            ],
        )?;
        transaction.commit()?;
        Ok(membership)
    }

    /// Stops syncing `collection`. Its notes stay, and so do what this node
    /// mirrored and queued of it, which go on from there once it accepts the
    /// collection from the same hub again. False when it was not accepted.
    pub fn leave_collection(&self, collection: &str) -> Result<bool, MemoryJournalError> {
        Ok(self.write_one(
            LEAVE_OPERATION,
            "UPDATE memory_sync_accepted SET active = 0 WHERE collection = ?1 AND active = 1",
            [collection],
        )? > 0)
    }

    /// Every accepted collection with the hub it was accepted from.
    pub fn accepted_collections(&self) -> Result<Vec<(String, String)>, MemoryJournalError> {
        self.sync_rows(
            "SELECT collection, hub FROM memory_sync_accepted WHERE active = 1 ORDER BY collection",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Whether this node mirrors `collection` from a hub.
    pub fn mirrors(&self, collection: &str) -> Result<bool, MemoryJournalError> {
        Ok(self
            .connection()
            .query_row(
                "SELECT 1 FROM memory_sync_accepted WHERE collection = ?1 AND active = 1",
                [collection],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Replaces what hub `hub` offers this node.
    pub fn set_offers(
        &self,
        hub: &str,
        collections: &BTreeSet<String>,
    ) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(OFFERS_OPERATION)?;
        transaction.execute("DELETE FROM memory_sync_offers WHERE hub = ?1", [hub])?;
        for collection in collections {
            transaction.execute(
                "INSERT INTO memory_sync_offers (hub, collection) VALUES (?1, ?2)",
                params![hub, collection],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Every collection a hub offered, with that hub, as it last said.
    pub fn offers(&self) -> Result<Vec<(String, String)>, MemoryJournalError> {
        self.sync_rows(
            "SELECT hub, collection FROM memory_sync_offers ORDER BY collection, hub",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// What this node mirrors of note `name` of `collection`.
    pub fn mirrored_of(
        &self,
        collection: &str,
        name: &str,
    ) -> Result<Mirrored, MemoryJournalError> {
        Ok(mirror_row(self.connection(), collection, name)?.unwrap_or_default())
    }

    /// What this node mirrors of `collection`, by note name.
    pub fn mirrored(
        &self,
        collection: &str,
    ) -> Result<HashMap<String, Mirrored>, MemoryJournalError> {
        self.sync_rows(
            "SELECT name, version, hash, erased FROM memory_sync_mirror WHERE collection = ?1",
            [collection],
            |row| Ok((row.get(0)?, mirrored(row, 1)?)),
        )
    }

    /// The hub `collection` is accepted from and the generation of that
    /// acceptance, while it is not left.
    pub fn acceptance(&self, collection: &str) -> Result<Option<Acceptance>, MemoryJournalError> {
        self.connection()
            .query_row(
                "SELECT hub, generation FROM memory_sync_accepted \
                 WHERE collection = ?1 AND active = 1",
                [collection],
                |row| Ok((row.get(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .map(|(hub, generation)| {
                Ok(Acceptance {
                    hub,
                    generation: row_id(generation)?,
                })
            })
            .transpose()
    }

    /// Queues an edit or delete of note `name` to send, and answers its id.
    /// It replaces the newest change of the note while that is an edit or a
    /// delete never sent, which keeps its base and id; otherwise it follows.
    /// `None`, and nothing queued, unless `source` still stands: the
    /// collection is accepted under `source`'s acceptance, and an edit's
    /// text is the note's live entry `source.seq`, which no Forget blanked,
    /// or a delete's note is deleted on purpose and has no live entry.
    pub fn queue_change(
        &self,
        collection: &str,
        source: &Collected<'_>,
        change: &Outgoing,
    ) -> Result<Option<u64>, MemoryJournalError> {
        let transaction = self.begin_write(QUEUE_OPERATION)?;
        let stands: bool = transaction.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM memory_sync_accepted WHERE collection = ?1 \
                    AND hub = ?2 AND generation = ?3 AND active = 1) \
                 AND CASE WHEN ?6 IS NULL THEN \
                    EXISTS (SELECT 1 FROM memory_sync_deleted WHERE scope = ?4 AND name = ?5) \
                    AND NOT EXISTS (SELECT 1 FROM memory_entries \
                        WHERE scope = ?4 AND name = ?5 AND {LIVE}) \
                 ELSE EXISTS (SELECT 1 FROM memory_entries WHERE scope = ?4 AND name = ?5 \
                    AND seq = ?6 AND hash IS ?7 AND {LIVE}) END"
            ),
            params![
                collection,
                source.acceptance.hub,
                sql_u64(source.acceptance.generation)?,
                source.scope,
                change.name,
                source.seq.map(sql_u64).transpose()?,
                change.hash
            ],
            |row| row.get(0),
        )?;
        if !stands {
            return Ok(None);
        }
        let newest: Option<(i64, bool, bool)> = transaction
            .query_row(
                "SELECT id, forget, sent FROM memory_sync_outbox WHERE collection = ?1 \
                 AND name = ?2 ORDER BY id DESC LIMIT 1",
                params![collection, change.name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let id: i64 = match newest {
            Some((id, false, false)) => {
                transaction.execute(
                    "UPDATE memory_sync_outbox SET body = ?2, hash = ?3 WHERE id = ?1",
                    params![id, change.body, change.hash],
                )?;
                id
            }
            _ => transaction.query_row(
                "INSERT INTO memory_sync_outbox (collection, name, base, body, hash) \
                 VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
                params![
                    collection,
                    change.name,
                    change.base.map(sql_u64).transpose()?,
                    change.body,
                    change.hash
                ],
                |row| row.get(0),
            )?,
        };
        transaction.commit()?;
        row_id(id).map(Some)
    }

    /// The changes of `collection` this node has yet to see answered,
    /// oldest first, without their text.
    pub fn outbox(&self, collection: &str) -> Result<Vec<Queued>, MemoryJournalError> {
        self.sync_rows(
            "SELECT id, name, hash, forget, sent FROM memory_sync_outbox \
             WHERE collection = ?1 ORDER BY id",
            [collection],
            |row| {
                Ok(Queued {
                    id: row_u64(row, 0, ID_FIELD)?,
                    name: row.get(1)?,
                    hash: row.get(2)?,
                    forget: row.get(3)?,
                    sent: row.get(4)?,
                })
            },
        )
    }

    /// The bytes of text queued to send for `collection`.
    pub fn outbox_bytes(&self, collection: &str) -> Result<u64, MemoryJournalError> {
        self.connection().query_row_and_then(
            "SELECT coalesce(sum(length(CAST(body AS BLOB))), 0) FROM memory_sync_outbox \
             WHERE collection = ?1",
            [collection],
            |row| row_u64(row, 0, ID_FIELD),
        )
    }

    /// The oldest change queued for a collection accepted from `hub`, sent
    /// already or of a collection not left, or the id the next change will
    /// take: `hub` keeps answers from there on, so a change sent before the
    /// collection was left gets its answer once it is accepted again.
    pub fn outbox_low(&self, hub: &str) -> Result<u64, MemoryJournalError> {
        self.connection().query_row_and_then(
            "SELECT coalesce((SELECT min(change.id) FROM memory_sync_outbox AS change \
                JOIN memory_sync_accepted AS accepted ON accepted.collection = change.collection \
                WHERE accepted.hub = ?1 AND (accepted.active = 1 OR change.sent = 1)), \
             (SELECT seq + 1 FROM sqlite_sequence WHERE name = 'memory_sync_outbox'), 1)",
            [hub],
            |row| row_u64(row, 0, ID_FIELD),
        )
    }

    /// Freezes change `id` to send it to `hub`: from now on it never
    /// changes, so whatever reaches the hub under its id is the same. `None`
    /// when its collection is not accepted from `hub` or no longer offered
    /// by it, or an older change of its note still waits for an answer.
    pub fn freeze(
        &self,
        hub: &str,
        id: u64,
    ) -> Result<Option<(String, Outgoing)>, MemoryJournalError> {
        let transaction = self.begin_write(FREEZE_OPERATION)?;
        let row = transaction
            .query_row(
                "SELECT collection, id, name, base, body, hash, forget FROM memory_sync_outbox \
                 AS change WHERE id = ?2 AND EXISTS (SELECT 1 FROM memory_sync_accepted \
                    WHERE collection = change.collection AND hub = ?1 AND active = 1) \
                 AND EXISTS (SELECT 1 FROM memory_sync_offers \
                    WHERE hub = ?1 AND collection = change.collection) \
                 AND NOT EXISTS (SELECT 1 FROM memory_sync_outbox AS older \
                    WHERE older.collection = change.collection AND older.name = change.name \
                    AND older.id < change.id)",
                params![hub, sql_u64(id)?],
                |row| Ok(outgoing(row)),
            )
            .optional()?
            .transpose()?;
        if row.is_some() {
            transaction.execute(
                "UPDATE memory_sync_outbox SET sent = 1 WHERE id = ?1",
                [sql_u64(id)?],
            )?;
            transaction.commit()?;
        }
        Ok(row)
    }

    /// Settles change `id`, which `hub` answered, in one step: the change
    /// goes, and when the hub took it the mirror records what the node now
    /// holds, and later changes of the note move to the version it made. A
    /// put kept as a conflict sibling while a Forget of its note waits adds
    /// the Forget of the sibling. False, and nothing changed, when the
    /// change's collection is not accepted from `hub`.
    pub fn settle(&self, hub: &str, id: u64, settle: &Settle) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(SETTLE_OPERATION)?;
        let row = transaction
            .query_row(
                "SELECT collection, id, name, base, body, hash, forget FROM memory_sync_outbox \
                 AS change WHERE id = ?2 AND EXISTS (SELECT 1 FROM memory_sync_accepted \
                    WHERE collection = change.collection AND hub = ?1 AND active = 1)",
                params![hub, sql_u64(id)?],
                |row| Ok(outgoing(row)),
            )
            .optional()?
            .transpose()?;
        let Some((collection, change)) = row else {
            return Ok(false);
        };
        transaction.execute(
            "DELETE FROM memory_sync_outbox WHERE id = ?1",
            [sql_u64(id)?],
        )?;
        match settle {
            Settle::Taken(answer) => settle_taken(&transaction, &collection, &change, answer)?,
            Settle::Dropped if change.forget => {
                transaction.execute(
                    "UPDATE memory_sync_mirror SET hash = NULL WHERE collection = ?1 AND name = ?2",
                    params![collection, change.name],
                )?;
            }
            Settle::Dropped => {}
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Whether the hub's versions of note `name` of `collection` wait for
    /// an answer: the note is forgotten here and the hub has not answered
    /// the Forget yet, or a change of it is on its way, whose answer
    /// decides what the note is.
    pub fn waits_for_answer(
        &self,
        collection: &str,
        scope: &str,
        name: &str,
    ) -> Result<bool, MemoryJournalError> {
        Ok(self
            .connection()
            .query_row(
                "SELECT 1 WHERE EXISTS (SELECT 1 FROM memory_sync_forgotten \
                 WHERE scope = ?2 AND name = ?3) OR EXISTS (SELECT 1 FROM memory_sync_outbox \
                 WHERE collection = ?1 AND name = ?3 AND (forget = 1 OR sent = 1))",
                params![collection, scope, name],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The notes of `scope` deleted on purpose and not written since.
    pub fn deleted_on_purpose(&self, scope: &str) -> Result<HashSet<String>, MemoryJournalError> {
        self.sync_rows(
            "SELECT name FROM memory_sync_deleted WHERE scope = ?1",
            [scope],
            |row| Ok(row.get(0)?),
        )
    }

    /// The Forgets of `scope` whose intent is committed and that have not
    /// run, oldest first.
    pub fn forget_intents(&self, scope: &str) -> Result<Vec<Intent>, MemoryJournalError> {
        self.sync_rows(
            "SELECT id, name, source, peer, op, digest, version, authority, folder \
             FROM memory_sync_forgotten WHERE scope = ?1 ORDER BY id",
            [scope],
            |row| {
                let source: String = row.get(2)?;
                let peer: Option<String> = row.get(3)?;
                let version = optional_u64(row, 6)?.unwrap_or_default();
                let erasure = match (source.as_str(), peer) {
                    (HUB_SOURCE, Some(hub)) => Erasure::FromHub { hub, version },
                    (NODE_SOURCE, Some(node)) => Erasure::FromNode {
                        op: AppliedOp {
                            node,
                            op: optional_u64(row, 4)?.unwrap_or_default(),
                            digest: row.get::<_, Option<[u8; 32]>>(5)?.unwrap_or_default(),
                        },
                        base: version,
                    },
                    (SIBLING_SOURCE, None) => Erasure::Sibling { version },
                    (LOCAL_SOURCE, None) => Erasure::Local,
                    _ => {
                        return Err(MemoryJournalError::Invalid {
                            field: SOURCE_FIELD,
                            value: source.clone(),
                        });
                    }
                };
                Ok(Intent {
                    id: row_u64(row, 0, ID_FIELD)?,
                    name: row.get(1)?,
                    erasure,
                    folder: row.get(8)?,
                    authority: optional_u64(row, 7)?,
                })
            },
        )
    }

    fn sync_rows<T, C: FromIterator<T>>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        read: impl FnMut(&rusqlite::Row<'_>) -> Result<T, MemoryJournalError>,
    ) -> Result<C, MemoryJournalError> {
        self.connection()
            .prepare(sql)?
            .query_and_then(params, read)?
            .collect()
    }
}

fn settle_taken(
    transaction: &Transaction<'_>,
    collection: &str,
    change: &Outgoing,
    answer: &Answer,
) -> Result<(), MemoryJournalError> {
    let name = change.name.as_str();
    let base = change.base.map(sql_u64).transpose()?;
    match (answer.version, change.forget) {
        (Some(version), forget) => {
            let version = sql_u64(version)?;
            let hash = change.hash.filter(|_| !forget);
            transaction.execute(MIRROR_UPSERT, params![collection, name, version, hash])?;
            if forget {
                transaction.execute(
                    "UPDATE memory_sync_mirror SET erased = max(coalesce(erased, 0), ?3) \
                     WHERE collection = ?1 AND name = ?2",
                    params![collection, name, version],
                )?;
            }
            transaction.execute(
                "UPDATE memory_sync_outbox SET base = ?3 WHERE collection = ?1 AND name = ?2 \
                 AND sent = 0 AND (base IS NULL OR base < ?3)",
                params![collection, name, version],
            )?;
        }
        (None, false) if change.body.is_some() => {
            transaction.execute(
                "INSERT INTO memory_sync_mirror (collection, name, hash) \
                 SELECT ?1, ?2, ?4 WHERE ?3 IS NULL \
                 ON CONFLICT(collection, name) DO UPDATE SET hash = excluded.hash \
                 WHERE memory_sync_mirror.version IS NULL",
                params![collection, name, base, change.hash],
            )?;
            transaction.execute(
                "UPDATE memory_sync_mirror SET hash = ?4 WHERE collection = ?1 AND name = ?2 \
                 AND ?3 IS NOT NULL AND version = ?3",
                params![collection, name, base, change.hash],
            )?;
            if let Some(sibling) = &answer.sibling
                && transaction.execute(
                    "INSERT INTO memory_sync_outbox (collection, name, base, forget) \
                     SELECT ?1, ?3, ?4, 1 WHERE EXISTS (SELECT 1 FROM memory_sync_outbox \
                        WHERE collection = ?1 AND name = ?2 AND forget = 1 AND sent = 0)",
                    params![collection, name, sibling.name, sql_u64(sibling.version)?],
                )? > 0
                && let Ok(collection) = Collection::new(collection)
            {
                intend(
                    transaction,
                    &collection.scope(),
                    None,
                    &sibling.name,
                    &Erasure::Sibling {
                        version: sibling.version,
                    },
                )?;
            }
        }
        (None, _) => {}
    }
    Ok(())
}

fn outgoing(row: &rusqlite::Row<'_>) -> Result<(String, Outgoing), MemoryJournalError> {
    Ok((
        row.get(0)?,
        Outgoing {
            id: row_u64(row, 1, ID_FIELD)?,
            name: row.get(2)?,
            base: optional_u64(row, 3)?,
            body: row.get(4)?,
            hash: row.get(5)?,
            forget: row.get(6)?,
        },
    ))
}

fn meta(row: &rusqlite::Row<'_>) -> Result<NoteMeta, MemoryJournalError> {
    Ok(NoteMeta {
        name: row.get(0)?,
        version: row_u64(row, 1, VERSION_FIELD)?,
        hash: row.get(2)?,
        erased: optional_u64(row, 3)?,
    })
}

fn mirrored(row: &rusqlite::Row<'_>, from: usize) -> Result<Mirrored, MemoryJournalError> {
    Ok(Mirrored {
        version: optional_u64(row, from)?,
        hash: row.get(from + 1)?,
        erased: optional_u64(row, from + 2)?,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        Answer, AppliedOp, Collected, Membership, Mirrored, Outgoing, Settle, SyncLedger, receipt,
    };
    use crate::StateDir;
    use crate::memory_collections::Collection;
    use crate::memory_journal::{EntryOrigin, JournalChange, MemoryJournal, Provenance, body_hash};

    const COLLECTION: &str = "team";
    const OTHER_COLLECTION: &str = "trail";
    const SCOPE: &str = "global/team";
    const HUB: &str = "hub-a";
    const OTHER_HUB: &str = "hub-b";
    const NODE: &str = "node-a";
    const NAME: &str = "release.md";
    const BODY: &str = "# Release\nTag from main.";
    const VERSION: u64 = 4;

    fn journal() -> (TempDir, MemoryJournal) {
        let root = tempdir().unwrap();
        let journal = MemoryJournal::open(&StateDir::from_path(root.path().to_path_buf())).unwrap();
        (root, journal)
    }

    fn put(base: Option<u64>) -> Outgoing {
        Outgoing {
            id: 0,
            name: NAME.to_owned(),
            base,
            body: Some(BODY.to_owned()),
            hash: Some(body_hash(BODY)),
            forget: false,
        }
    }

    /// Queues an edit of the note over `base` in `collection`, as the node
    /// collects it from the note's live entry, and answers its id.
    fn queued(journal: &MemoryJournal, collection: &str, base: Option<u64>) -> u64 {
        let scope = Collection::new(collection).unwrap().scope();
        let note = JournalChange::Note {
            name: NAME.to_owned(),
            body: BODY.to_owned(),
            created_ms: 0,
            provenance: Provenance::default(),
        };
        journal
            .append(&scope, note, &EntryOrigin::External, || Ok(()))
            .unwrap();
        let seq = journal.live(&scope, NAME).unwrap().unwrap().meta.seq;
        let acceptance = journal.acceptance(collection).unwrap().unwrap();
        let source = Collected {
            acceptance: &acceptance,
            scope: &scope,
            seq: Some(seq),
        };
        journal
            .queue_change(collection, &source, &put(base))
            .unwrap()
            .unwrap()
    }

    fn offered(journal: &MemoryJournal, hub: &str) {
        journal
            .set_offers(hub, &[COLLECTION.to_owned()].into())
            .unwrap();
    }

    fn mirrored(journal: &MemoryJournal, hub: &str) -> bool {
        journal
            .record_sync(
                SCOPE,
                &SyncLedger::Mirror {
                    collection: COLLECTION.to_owned(),
                    hub: hub.to_owned(),
                    name: NAME.to_owned(),
                    version: VERSION,
                    hash: Some(body_hash(BODY)),
                    restore: false,
                    erased: None,
                },
            )
            .unwrap()
    }

    #[test_case(HUB, false ; "the_same_hub_keeps_them")]
    #[test_case(OTHER_HUB, true ; "another_hub_drops_them")]
    fn accepting_a_collection_again_from(hub: &str, dropped: bool) {
        let (_root, journal) = journal();
        journal.accept_collection(COLLECTION, HUB, 0).unwrap();
        assert!(mirrored(&journal, HUB));
        queued(&journal, COLLECTION, Some(VERSION));

        journal.accept_collection(COLLECTION, hub, 0).unwrap();

        assert_eq!(journal.mirrored(COLLECTION).unwrap().is_empty(), dropped);
        assert_eq!(journal.outbox(COLLECTION).unwrap().is_empty(), dropped);
    }

    #[test]
    fn a_hub_the_collection_is_not_accepted_from_mirrors_and_settles_nothing() {
        let (_root, journal) = journal();
        journal.accept_collection(COLLECTION, OTHER_HUB, 0).unwrap();
        offered(&journal, HUB);
        let id = queued(&journal, COLLECTION, None);

        assert!(!mirrored(&journal, HUB));
        assert_eq!(journal.freeze(HUB, id).unwrap(), None);
        assert!(!journal.settle(HUB, id, &Settle::Dropped).unwrap());
        assert_eq!(
            journal.mirrored(COLLECTION).unwrap().get(NAME),
            None::<&Mirrored>
        );
        assert_eq!(journal.outbox(COLLECTION).unwrap().len(), 1);
    }

    #[test]
    fn accepting_again_after_leaving_keeps_a_sent_change_and_numbers_an_unsent_one_anew() {
        let (_root, journal) = journal();
        journal.accept_collection(COLLECTION, HUB, 0).unwrap();
        offered(&journal, HUB);
        let sent = queued(&journal, COLLECTION, None);
        journal.freeze(HUB, sent).unwrap().unwrap();
        let unsent = queued(&journal, COLLECTION, None);
        journal.leave_collection(COLLECTION).unwrap();

        assert_eq!(
            journal.accept_collection(COLLECTION, HUB, 0).unwrap(),
            Membership::Changed
        );

        let outbox = journal.outbox(COLLECTION).unwrap();
        assert_eq!((outbox[0].id, outbox[0].sent), (sent, true));
        assert_eq!(outbox.len(), 2);
        assert!(outbox[1].id > unsent && !outbox[1].sent);
    }

    #[test]
    fn accepting_again_takes_the_next_generation_and_ends_what_was_collected_before() {
        let (_root, journal) = journal();
        journal.accept_collection(COLLECTION, HUB, 0).unwrap();
        let before = journal.acceptance(COLLECTION).unwrap().unwrap();
        journal.leave_collection(COLLECTION).unwrap();
        journal.accept_collection(COLLECTION, HUB, 0).unwrap();
        let source = Collected {
            acceptance: &before,
            scope: SCOPE,
            seq: None,
        };

        let stale = journal
            .queue_change(COLLECTION, &source, &put(None))
            .unwrap();

        assert_eq!(
            journal.acceptance(COLLECTION).unwrap().unwrap().generation,
            before.generation + 1
        );
        assert_eq!(stale, None);
    }

    #[test_case(false ; "an_unsent_change_of_a_left_collection_counts_for_nothing")]
    #[test_case(true ; "a_sent_change_of_a_left_collection_keeps_its_answer")]
    fn the_oldest_change(sent: bool) {
        let (_root, journal) = journal();
        journal.accept_collection(OTHER_COLLECTION, HUB, 0).unwrap();
        journal
            .set_offers(HUB, &[OTHER_COLLECTION.to_owned()].into())
            .unwrap();
        let left = queued(&journal, OTHER_COLLECTION, None);
        if sent {
            journal.freeze(HUB, left).unwrap().unwrap();
        }
        journal.leave_collection(OTHER_COLLECTION).unwrap();
        journal.accept_collection(COLLECTION, HUB, 0).unwrap();
        let waiting = queued(&journal, COLLECTION, None);

        let low = journal.outbox_low(HUB).unwrap();

        assert_eq!(low, if sent { left } else { waiting });
        assert_eq!(journal.outbox_low(OTHER_HUB).unwrap(), waiting + 1);
    }

    #[test]
    fn a_change_of_a_collection_the_hub_no_longer_offers_is_never_frozen() {
        let (_root, journal) = journal();
        journal.accept_collection(COLLECTION, HUB, 0).unwrap();
        offered(&journal, HUB);
        let id = queued(&journal, COLLECTION, None);
        journal.set_offers(HUB, &[].into()).unwrap();

        assert_eq!(journal.freeze(HUB, id).unwrap(), None);
    }

    #[test]
    fn a_dropped_forget_leaves_no_text_held_to_bring_back() {
        let (_root, journal) = journal();
        journal.accept_collection(COLLECTION, HUB, 0).unwrap();
        offered(&journal, HUB);
        assert!(mirrored(&journal, HUB));
        journal.forget(SCOPE, NAME, || Ok(())).unwrap();
        let forget = journal.outbox(COLLECTION).unwrap()[0].id;
        journal.freeze(HUB, forget).unwrap().unwrap();

        journal.settle(HUB, forget, &Settle::Dropped).unwrap();

        let mirror = journal.mirrored(COLLECTION).unwrap().remove(NAME).unwrap();
        assert_eq!((mirror.version, mirror.hash), (Some(VERSION), None));
    }

    #[test]
    fn a_second_change_of_a_note_is_frozen_only_once_the_first_is_settled() {
        let (_root, journal) = journal();
        journal.accept_collection(COLLECTION, HUB, 0).unwrap();
        offered(&journal, HUB);
        let first = queued(&journal, COLLECTION, None);
        journal.freeze(HUB, first).unwrap().unwrap();
        let second = queued(&journal, COLLECTION, None);

        let held_back = journal.freeze(HUB, second).unwrap();
        journal.settle(HUB, first, &Settle::Dropped).unwrap();
        let released = journal.freeze(HUB, second).unwrap();

        assert_ne!(first, second);
        assert_eq!(held_back, None);
        assert!(released.is_some());
    }

    #[test]
    fn a_floor_drops_the_answers_below_it_and_never_goes_down() {
        let (_root, journal) = journal();
        journal.add_sync_member(COLLECTION, NODE).unwrap();
        let op = |op| AppliedOp {
            node: NODE.to_owned(),
            op,
            digest: [op as u8; 32],
        };
        for id in [1, 2] {
            journal
                .record_answer(COLLECTION, &op(id), &Answer::default())
                .unwrap();
        }

        let raised = journal.advance_floor(NODE, 2).unwrap();
        let kept = journal.advance_floor(NODE, 1).unwrap();

        assert_eq!((raised, kept), (2, 2));
        assert_eq!(receipt(journal.connection(), &op(1)).unwrap(), None);
        assert!(receipt(journal.connection(), &op(2)).unwrap().is_some());
    }
}
