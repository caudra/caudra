//! What keeps a global memory collection in step between a hub and the nodes
//! linked to it. The note files stay the truth on every machine; these rows
//! only say which version of each note a machine holds or sent.
//!
//! On the hub: the nodes each collection is shared with, the collection's
//! version sequence, the version and text of each note as last synced with
//! the version of its latest Forget, and the answer to each change a node
//! sent. On a node: the collections it accepted and from which hub, the
//! collections its hubs offer it, the version of each mirrored note, and the
//! changes it has yet to send.
//!
//! The journal marks a note of a synced collection that was deleted on
//! purpose, or forgotten, so the sync tells those from a file that went
//! missing, which it restores.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{OptionalExtension, Transaction, params};

use crate::memory_collections::Collection;
use crate::memory_journal::{MemoryJournal, MemoryJournalError, body_hash, row_u64};

const ADD_MEMBER_OPERATION: &str = "memory sync add member";
const REMOVE_MEMBER_OPERATION: &str = "memory sync remove member";
const DROP_NODE_OPERATION: &str = "memory sync drop node";
const SET_NOTE_OPERATION: &str = "memory sync set note";
const ERASE_NOTE_OPERATION: &str = "memory sync erase note";
const RECORD_OPERATION: &str = "memory sync record answer";
const PRUNE_OPERATION: &str = "memory sync prune answers";
const ACCEPT_OPERATION: &str = "memory sync accept";
const LEAVE_OPERATION: &str = "memory sync leave";
const OFFERS_OPERATION: &str = "memory sync offers";
const MIRROR_OPERATION: &str = "memory sync mirror";
const ERASED_HERE_OPERATION: &str = "memory sync erased here";
const QUEUE_OPERATION: &str = "memory sync queue";
const QUEUE_FORGET_OPERATION: &str = "memory sync queue forget";
const MARK_SENT_OPERATION: &str = "memory sync mark sent";
const ANSWER_OPERATION: &str = "memory sync answer";
const CLEAR_FORGOTTEN_OPERATION: &str = "memory sync clear forgotten";
const VERSION_FIELD: &str = "synced version";
const ID_FIELD: &str = "sync row id";
/// Holds for a collection `?1` this machine keeps any sync state of: one it
/// accepted from a hub (even one it left since), or one it shares or shared
/// with a node. Deletes and Forgets made while sync pauses still travel once
/// it resumes.
const SYNCED: &str = "(EXISTS (SELECT 1 FROM memory_sync_accepted WHERE collection = ?1) \
     OR EXISTS (SELECT 1 FROM memory_sync_members WHERE collection = ?1) \
     OR EXISTS (SELECT 1 FROM memory_sync_notes WHERE collection = ?1))";
const MIRROR_UPSERT: &str = "INSERT INTO memory_sync_mirror (collection, name, version, hash) \
     VALUES (?1, ?2, ?3, ?4) ON CONFLICT(collection, name) \
     DO UPDATE SET version = excluded.version, hash = excluded.hash \
     WHERE excluded.version >= memory_sync_mirror.version";
const NEXT_VERSION: &str = "INSERT INTO memory_sync_heads (collection, version) VALUES (?1, 1) \
     ON CONFLICT(collection) DO UPDATE SET version = version + 1 RETURNING version";

/// Schema 66.
pub(crate) const TABLES: &str = r#"
CREATE TABLE memory_sync_members (
    collection TEXT NOT NULL,
    node       TEXT NOT NULL,
    PRIMARY KEY(collection, node)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_heads (
    collection TEXT PRIMARY KEY,
    version    INTEGER NOT NULL CHECK(version >= 0)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_notes (
    collection TEXT NOT NULL,
    name       TEXT NOT NULL,
    version    INTEGER NOT NULL CHECK(version >= 0),
    body       TEXT,
    erased     INTEGER CHECK(erased <= version),
    PRIMARY KEY(collection, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_applied (
    node    TEXT NOT NULL,
    op      INTEGER NOT NULL,
    digest  BLOB NOT NULL CHECK(length(digest) = 32),
    version INTEGER,
    PRIMARY KEY(node, op)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_accepted (
    collection  TEXT PRIMARY KEY,
    hub         TEXT NOT NULL,
    accepted_ms INTEGER NOT NULL,
    active      INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0, 1))
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_offers (
    hub        TEXT NOT NULL,
    collection TEXT NOT NULL,
    PRIMARY KEY(hub, collection)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_mirror (
    collection TEXT NOT NULL,
    name       TEXT NOT NULL,
    version    INTEGER NOT NULL CHECK(version >= 0),
    hash       BLOB CHECK(length(hash) = 32),
    PRIMARY KEY(collection, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_outbox (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    collection TEXT NOT NULL,
    name       TEXT NOT NULL,
    base       INTEGER,
    body       TEXT,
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
    scope TEXT NOT NULL,
    name  TEXT NOT NULL,
    PRIMARY KEY(scope, name)
) STRICT, WITHOUT ROWID;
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

impl SyncedNote {
    /// Whether this version is the note's Forget rather than a tombstone.
    pub fn forgotten(&self) -> bool {
        self.erased == Some(self.version)
    }
}

/// A change a node has yet to send: an edit, or a delete when `body` is
/// `None`, made over the version `base`, or a Forget of what it held at
/// `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub id: u64,
    pub name: String,
    pub base: Option<u64>,
    pub body: Option<String>,
    pub forget: bool,
}

/// What a node mirrors of one note: the hub's version, and the hash of its
/// text, `None` when that version is a tombstone or a Forget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirrored {
    pub version: u64,
    pub hash: Option<[u8; 32]>,
}

/// Change `op` of node `node`, whose frame hashes to `digest`, recorded with
/// the write that answers it so a replay gets the same answer.
#[derive(Debug, Clone)]
pub struct AppliedOp<'a> {
    pub node: &'a str,
    pub op: u64,
    pub digest: [u8; 32],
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

/// Marks note `name` of `scope` as deleted on purpose, when `scope` is a
/// collection this machine syncs.
pub(crate) fn mark_deleted(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
) -> Result<(), MemoryJournalError> {
    mark(transaction, "memory_sync_deleted", scope, name)
}

/// Marks note `name` of `scope` as forgotten, when `scope` is a collection
/// this machine syncs.
pub(crate) fn mark_forgotten(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
) -> Result<(), MemoryJournalError> {
    mark(transaction, "memory_sync_forgotten", scope, name)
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

fn mark(
    transaction: &Transaction<'_>,
    table: &str,
    scope: &str,
    name: &str,
) -> Result<(), MemoryJournalError> {
    let Some(collection) = Collection::from_scope(scope) else {
        return Ok(());
    };
    transaction.execute(
        &format!(
            "INSERT INTO {table} (scope, name) SELECT ?2, ?3 WHERE {SYNCED} \
             ON CONFLICT(scope, name) DO NOTHING"
        ),
        params![collection.as_str(), scope, name],
    )?;
    Ok(())
}

fn unmark_forgotten(
    transaction: &Transaction<'_>,
    scope: &str,
    name: &str,
) -> Result<(), MemoryJournalError> {
    transaction.execute(
        "DELETE FROM memory_sync_forgotten WHERE scope = ?1 AND name = ?2",
        params![scope, name],
    )?;
    Ok(())
}

fn version(value: u64) -> Result<i64, MemoryJournalError> {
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

fn record_answer(
    transaction: &Transaction<'_>,
    op: &AppliedOp<'_>,
    answer: Option<u64>,
) -> Result<(), MemoryJournalError> {
    transaction.execute(
        "INSERT INTO memory_sync_applied (node, op, digest, version) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(node, op) DO UPDATE SET digest = excluded.digest, version = excluded.version",
        params![
            op.node,
            version(op.op)?,
            op.digest,
            answer.map(version).transpose()?
        ],
    )?;
    Ok(())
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

    /// Drops every membership of `node` and the answers kept for its
    /// changes, as its revocation does.
    pub fn drop_sync_node(&self, node: &str) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(DROP_NODE_OPERATION)?;
        transaction.execute("DELETE FROM memory_sync_members WHERE node = ?1", [node])?;
        transaction.execute("DELETE FROM memory_sync_applied WHERE node = ?1", [node])?;
        transaction.commit()?;
        Ok(())
    }

    /// Every note of `collection` the hub synced with a version above
    /// `after`, oldest first.
    pub fn synced_notes(
        &self,
        collection: &str,
        after: u64,
    ) -> Result<Vec<SyncedNote>, MemoryJournalError> {
        self.sync_rows(
            "SELECT name, version, body, erased FROM memory_sync_notes \
             WHERE collection = ?1 AND version > ?2 ORDER BY version",
            params![collection, version(after)?],
            synced_note,
        )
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
                |row| Ok(synced_note(row)),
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

    /// Records `body` as note `name`'s next version, a tombstone when
    /// `None`, and answers that version. `op`, when set, is the node change
    /// this write answers: with this version when `own` is true, else with
    /// none, as a conflict sibling answers the change of another name.
    pub fn set_synced_note(
        &self,
        collection: &str,
        name: &str,
        body: Option<&str>,
        op: Option<(&AppliedOp<'_>, bool)>,
    ) -> Result<u64, MemoryJournalError> {
        let transaction = self.begin_write(SET_NOTE_OPERATION)?;
        let next = transaction.query_row_and_then(NEXT_VERSION, [collection], |row| {
            row_u64(row, 0, VERSION_FIELD)
        })?;
        transaction.execute(
            "INSERT INTO memory_sync_notes (collection, name, version, body) \
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(collection, name) \
             DO UPDATE SET version = excluded.version, body = excluded.body",
            params![collection, name, version(next)?, body],
        )?;
        if let Some((op, own)) = op {
            record_answer(&transaction, op, own.then_some(next))?;
        }
        transaction.commit()?;
        Ok(next)
    }

    /// Forgets note `name` of `collection` on the hub, whose journal scope
    /// is `scope`: its text goes, the Forget takes the next version, which
    /// every member holding an older one is sent, and the note's Forget mark
    /// goes with it. `op`, when set, is the node change this answers.
    pub fn erase_synced_note(
        &self,
        collection: &str,
        scope: &str,
        name: &str,
        op: Option<&AppliedOp<'_>>,
    ) -> Result<u64, MemoryJournalError> {
        let transaction = self.begin_write(ERASE_NOTE_OPERATION)?;
        let next = transaction.query_row_and_then(NEXT_VERSION, [collection], |row| {
            row_u64(row, 0, VERSION_FIELD)
        })?;
        transaction.execute(
            "INSERT INTO memory_sync_notes (collection, name, version, body, erased) \
             VALUES (?1, ?2, ?3, NULL, ?3) ON CONFLICT(collection, name) \
             DO UPDATE SET version = excluded.version, body = NULL, erased = excluded.erased",
            params![collection, name, version(next)?],
        )?;
        unmark_forgotten(&transaction, scope, name)?;
        if let Some(op) = op {
            record_answer(&transaction, op, Some(next))?;
        }
        transaction.commit()?;
        Ok(next)
    }

    /// The answer recorded for change `op` of `node` when its frame hashed
    /// to `digest`: `Some(version)` once answered. Another digest under the
    /// same id is another change.
    pub fn applied_answer(
        &self,
        node: &str,
        op: u64,
        digest: &[u8; 32],
    ) -> Result<Option<Option<u64>>, MemoryJournalError> {
        self.connection()
            .query_row(
                "SELECT version FROM memory_sync_applied WHERE node = ?1 AND op = ?2 AND digest = ?3",
                params![node, version(op)?, digest],
                |row| Ok(optional_u64(row, 0)),
            )
            .optional()?
            .transpose()
    }

    /// Records the answer to change `op` that wrote nothing.
    pub fn record_applied(
        &self,
        op: &AppliedOp<'_>,
        answer: Option<u64>,
    ) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(RECORD_OPERATION)?;
        record_answer(&transaction, op, answer)?;
        transaction.commit()?;
        Ok(())
    }

    /// Drops the answers kept for the changes of `node` below `low`, which
    /// it no longer holds to send.
    pub fn prune_applied(&self, node: &str, low: u64) -> Result<(), MemoryJournalError> {
        self.write_one(
            PRUNE_OPERATION,
            "DELETE FROM memory_sync_applied WHERE node = ?1 AND op < ?2",
            params![node, version(low)?],
        )?;
        Ok(())
    }

    /// Accepts `collection` from hub `hub`. Accepting it from another hub
    /// than before drops what this node mirrored and queued of the old one.
    /// Refused while this machine shares the collection itself.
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
        if before.as_ref().is_some_and(|(before, _)| before != hub) {
            for table in ["memory_sync_mirror", "memory_sync_outbox"] {
                transaction.execute(
                    &format!("DELETE FROM {table} WHERE collection = ?1"),
                    [collection],
                )?;
            }
        }
        transaction.execute(
            "INSERT INTO memory_sync_accepted (collection, hub, accepted_ms, active) \
             VALUES (?1, ?2, ?3, 1) ON CONFLICT(collection) DO UPDATE SET hub = excluded.hub, \
             accepted_ms = excluded.accepted_ms, active = 1",
            params![collection, hub, now_ms],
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

    /// What this node mirrors of `collection`, by note name.
    pub fn mirrored(
        &self,
        collection: &str,
    ) -> Result<HashMap<String, Mirrored>, MemoryJournalError> {
        self.sync_rows(
            "SELECT name, version, hash FROM memory_sync_mirror WHERE collection = ?1",
            [collection],
            |row| {
                Ok((
                    row.get(0)?,
                    Mirrored {
                        version: row_u64(row, 1, VERSION_FIELD)?,
                        hash: row.get(2)?,
                    },
                ))
            },
        )
    }

    /// Records that this node holds `mirrored` of note `name`, unless it
    /// holds a newer version already. False when it did.
    pub fn set_mirrored(
        &self,
        collection: &str,
        name: &str,
        mirrored: &Mirrored,
    ) -> Result<bool, MemoryJournalError> {
        Ok(self.write_one(
            MIRROR_OPERATION,
            MIRROR_UPSERT,
            params![collection, name, version(mirrored.version)?, mirrored.hash],
        )? > 0)
    }

    /// Records that this node applied the hub's Forget of note `name` at
    /// `erased`: the mirror holds that version and no text, the Forget mark
    /// applying it left goes, and so does every queued edit or delete of the
    /// note, which was made over what the Forget erased.
    pub fn erased_here(
        &self,
        collection: &str,
        scope: &str,
        name: &str,
        erased: u64,
    ) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(ERASED_HERE_OPERATION)?;
        transaction.execute(
            MIRROR_UPSERT,
            params![collection, name, version(erased)?, None::<[u8; 32]>],
        )?;
        unmark_forgotten(&transaction, scope, name)?;
        transaction.execute(
            "DELETE FROM memory_sync_outbox WHERE collection = ?1 AND name = ?2 AND forget = 0",
            params![collection, name],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Queues an edit or delete of note `name` to send, and answers its id.
    /// It replaces the newest change of the note while that is an edit or a
    /// delete never sent, which keeps its base and id; otherwise it follows.
    pub fn queue_change(
        &self,
        collection: &str,
        change: &Outgoing,
    ) -> Result<u64, MemoryJournalError> {
        let transaction = self.begin_write(QUEUE_OPERATION)?;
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
                    "UPDATE memory_sync_outbox SET body = ?2 WHERE id = ?1",
                    params![id, change.body],
                )?;
                id
            }
            _ => transaction.query_row(
                "INSERT INTO memory_sync_outbox (collection, name, base, body) \
                 VALUES (?1, ?2, ?3, ?4) RETURNING id",
                params![
                    collection,
                    change.name,
                    change.base.map(version).transpose()?,
                    change.body
                ],
                |row| row.get(0),
            )?,
        };
        transaction.commit()?;
        u64::try_from(id).map_err(|_| MemoryJournalError::Invalid {
            field: ID_FIELD,
            value: id.to_string(),
        })
    }

    /// Queues the Forget of note `name`, which `scope`'s journal marked,
    /// over the version this node mirrors of it, and drops the mark in the
    /// same step.
    pub fn queue_forget(
        &self,
        collection: &str,
        scope: &str,
        name: &str,
    ) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(QUEUE_FORGET_OPERATION)?;
        transaction.execute(
            "INSERT INTO memory_sync_outbox (collection, name, base, forget) VALUES (?1, ?2, \
             (SELECT version FROM memory_sync_mirror WHERE collection = ?1 AND name = ?2), 1)",
            params![collection, name],
        )?;
        unmark_forgotten(&transaction, scope, name)?;
        transaction.commit()?;
        Ok(())
    }

    /// The changes of `collection` this node has yet to send, oldest first.
    pub fn outbox(&self, collection: &str) -> Result<Vec<Outgoing>, MemoryJournalError> {
        self.sync_rows(
            "SELECT id, name, base, body, forget FROM memory_sync_outbox \
             WHERE collection = ?1 ORDER BY id",
            [collection],
            |row| {
                Ok(Outgoing {
                    id: row_u64(row, 0, ID_FIELD)?,
                    name: row.get(1)?,
                    base: optional_u64(row, 2)?,
                    body: row.get(3)?,
                    forget: row.get(4)?,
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

    /// The oldest queued change's id, or the id the next will take: no
    /// change below it is still queued.
    pub fn outbox_low(&self) -> Result<u64, MemoryJournalError> {
        self.connection().query_row_and_then(
            "SELECT coalesce((SELECT min(id) FROM memory_sync_outbox), \
             (SELECT seq + 1 FROM sqlite_sequence WHERE name = 'memory_sync_outbox'), 1)",
            [],
            |row| row_u64(row, 0, ID_FIELD),
        )
    }

    /// Notes that change `id` went out, so a later change of its note
    /// follows it instead of replacing it.
    pub fn mark_sent(&self, id: u64) -> Result<(), MemoryJournalError> {
        self.write_one(
            MARK_SENT_OPERATION,
            "UPDATE memory_sync_outbox SET sent = 1 WHERE id = ?1",
            [version(id)?],
        )?;
        Ok(())
    }

    /// Takes the hub's answer to change `id`, in one step: the change
    /// goes, and when the hub took it (`applied`) the mirror records what
    /// the node now holds. `Some(version)` is the version the change gave
    /// its note, which later changes of the note queued over the same base
    /// move to; `None` is a change the hub took without a version of its
    /// own, as a conflict kept beside the note. A refused Forget stays
    /// done here: the mirror keeps no text of the note, so the hub sends it
    /// again only once it holds a newer version.
    pub fn answer(
        &self,
        id: u64,
        applied: bool,
        answer: Option<u64>,
    ) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(ANSWER_OPERATION)?;
        let change = transaction
            .query_row(
                "SELECT collection, id, name, base, body, forget FROM memory_sync_outbox \
                 WHERE id = ?1",
                [version(id)?],
                |row| Ok(queued(row)),
            )
            .optional()?
            .transpose()?;
        let Some((collection, change)) = change else {
            return Ok(());
        };
        transaction.execute(
            "DELETE FROM memory_sync_outbox WHERE id = ?1",
            [version(id)?],
        )?;
        if applied {
            let hash = change
                .body
                .as_deref()
                .filter(|_| !change.forget)
                .map(body_hash);
            match (answer, hash) {
                (Some(answer), hash) => {
                    transaction.execute(
                        MIRROR_UPSERT,
                        params![collection, change.name, version(answer)?, hash],
                    )?;
                    transaction.execute(
                        "UPDATE memory_sync_outbox SET base = ?4 WHERE collection = ?1 \
                         AND name = ?2 AND id > ?3 AND base IS ?5",
                        params![
                            collection,
                            change.name,
                            version(id)?,
                            version(answer)?,
                            change.base.map(version).transpose()?
                        ],
                    )?;
                }
                (None, Some(hash)) => {
                    transaction.execute(
                        "INSERT INTO memory_sync_mirror (collection, name, version, hash) \
                         VALUES (?1, ?2, 0, ?3) ON CONFLICT(collection, name) \
                         DO UPDATE SET hash = excluded.hash",
                        params![collection, change.name, hash],
                    )?;
                }
                (None, None) => {}
            }
        } else if change.forget {
            transaction.execute(
                "UPDATE memory_sync_mirror SET hash = NULL WHERE collection = ?1 AND name = ?2",
                params![collection, change.name],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Whether note `name` of `collection` is forgotten here and the hub
    /// has not answered the Forget yet.
    pub fn forgetting(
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
                 WHERE collection = ?1 AND name = ?3 AND forget = 1)",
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

    /// The notes of `scope` forgotten since the sync last took them.
    pub fn forgotten(&self, scope: &str) -> Result<Vec<String>, MemoryJournalError> {
        self.sync_rows(
            "SELECT name FROM memory_sync_forgotten WHERE scope = ?1 ORDER BY name",
            [scope],
            |row| Ok(row.get(0)?),
        )
    }

    /// Drops the Forget mark of note `name`.
    pub fn clear_forgotten(&self, scope: &str, name: &str) -> Result<(), MemoryJournalError> {
        self.write_one(
            CLEAR_FORGOTTEN_OPERATION,
            "DELETE FROM memory_sync_forgotten WHERE scope = ?1 AND name = ?2",
            params![scope, name],
        )?;
        Ok(())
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

fn queued(row: &rusqlite::Row<'_>) -> Result<(String, Outgoing), MemoryJournalError> {
    Ok((
        row.get(0)?,
        Outgoing {
            id: row_u64(row, 1, ID_FIELD)?,
            name: row.get(2)?,
            base: optional_u64(row, 3)?,
            body: row.get(4)?,
            forget: row.get(5)?,
        },
    ))
}

fn synced_note(row: &rusqlite::Row<'_>) -> Result<SyncedNote, MemoryJournalError> {
    Ok(SyncedNote {
        name: row.get(0)?,
        version: row_u64(row, 1, VERSION_FIELD)?,
        body: row.get(2)?,
        erased: optional_u64(row, 3)?,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{AppliedOp, Membership, Mirrored, Outgoing, SyncedNote};
    use crate::StateDir;
    use crate::memory_collections::Collection;
    use crate::memory_journal::{EntryOrigin, JournalChange, MemoryJournal, Provenance, body_hash};

    const COLLECTION: &str = "work";
    const NAME: &str = "release.md";
    const OTHER_NAME: &str = "other.md";
    const BODY: &str = "# Release\nTag from main.";
    const EDIT: &str = "# Release\nTag from a release branch.";
    const HUB: &str = "hub-a";
    const OTHER_HUB: &str = "hub-b";
    const NODE: &str = "node-a";
    const CREATED_MS: i64 = 1_000;
    const OP: u64 = 7;

    fn journal() -> (TempDir, MemoryJournal) {
        let root = tempdir().unwrap();
        let journal = MemoryJournal::open(&StateDir::from_path(root.path().to_path_buf())).unwrap();
        (root, journal)
    }

    fn scope() -> String {
        Collection::new(COLLECTION).unwrap().scope()
    }

    fn note() -> JournalChange {
        JournalChange::Note {
            name: NAME.to_owned(),
            body: BODY.to_owned(),
            created_ms: CREATED_MS,
            provenance: Provenance::default(),
        }
    }

    fn delete() -> JournalChange {
        JournalChange::Delete {
            name: NAME.to_owned(),
            created_ms: CREATED_MS,
        }
    }

    fn put(base: Option<u64>, body: &str) -> Outgoing {
        Outgoing {
            id: 0,
            name: NAME.to_owned(),
            base,
            body: Some(body.to_owned()),
            forget: false,
        }
    }

    fn op(digest: &str) -> AppliedOp<'static> {
        AppliedOp {
            node: NODE,
            op: OP,
            digest: body_hash(digest),
        }
    }

    #[test_case(true, EntryOrigin::External, true ; "a_deliberate_delete_of_a_synced_collection")]
    #[test_case(false, EntryOrigin::External, false ; "a_collection_nobody_syncs")]
    #[test_case(true, EntryOrigin::Synced, false ; "a_delete_the_sync_applied")]
    fn the_journal_marks_deletes_meant_for_the_sync(
        synced: bool,
        origin: EntryOrigin,
        marked: bool,
    ) {
        let (_root, journal) = journal();
        if synced {
            journal
                .accept_collection(COLLECTION, HUB, CREATED_MS)
                .unwrap();
        }
        journal
            .append(&scope(), note(), &origin, || Ok(()))
            .unwrap();

        journal
            .append(&scope(), delete(), &origin, || Ok(()))
            .unwrap();

        assert_eq!(
            journal.deleted_on_purpose(&scope()).unwrap().contains(NAME),
            marked
        );
    }

    #[test]
    fn a_file_found_missing_is_no_deliberate_delete_and_a_new_version_clears_the_mark() {
        let (_root, journal) = journal();
        journal.add_sync_member(COLLECTION, NODE).unwrap();
        let origin = EntryOrigin::External;
        journal
            .append(&scope(), note(), &origin, || Ok(()))
            .unwrap();
        journal.reconcile(&scope(), &[delete()], &origin).unwrap();
        assert!(journal.deleted_on_purpose(&scope()).unwrap().is_empty());
        journal
            .append(&scope(), note(), &origin, || Ok(()))
            .unwrap();
        journal
            .append(&scope(), delete(), &origin, || Ok(()))
            .unwrap();

        journal
            .append(&scope(), note(), &origin, || Ok(()))
            .unwrap();

        assert!(journal.deleted_on_purpose(&scope()).unwrap().is_empty());
    }

    #[test_case(true ; "while_shared")]
    #[test_case(false ; "after_the_last_member_went")]
    fn forget_marks_a_note_of_a_collection_with_sync_state(shared: bool) {
        let (_root, journal) = journal();
        journal.add_sync_member(COLLECTION, NODE).unwrap();
        journal
            .set_synced_note(COLLECTION, NAME, Some(BODY), None)
            .unwrap();
        if !shared {
            journal.remove_sync_member(COLLECTION, NODE).unwrap();
        }
        journal
            .append(&scope(), note(), &EntryOrigin::External, || Ok(()))
            .unwrap();

        journal.forget(&scope(), NAME, || Ok(())).unwrap();

        assert_eq!(journal.forgotten(&scope()).unwrap(), [NAME]);
    }

    #[test]
    fn a_forget_takes_a_version_keeps_no_text_and_drops_the_mark_with_it() {
        let (_root, journal) = journal();
        journal.add_sync_member(COLLECTION, NODE).unwrap();
        journal
            .set_synced_note(COLLECTION, NAME, Some(BODY), None)
            .unwrap();
        journal
            .append(&scope(), note(), &EntryOrigin::External, || Ok(()))
            .unwrap();
        journal.forget(&scope(), NAME, || Ok(())).unwrap();

        let erased = journal
            .erase_synced_note(COLLECTION, &scope(), NAME, None)
            .unwrap();
        let recreated = journal
            .set_synced_note(COLLECTION, NAME, Some(EDIT), None)
            .unwrap();

        assert_eq!(erased, 2);
        assert!(journal.forgotten(&scope()).unwrap().is_empty());
        assert_eq!(
            journal.synced_note(COLLECTION, NAME).unwrap(),
            Some(SyncedNote {
                name: NAME.to_owned(),
                version: recreated,
                body: Some(EDIT.to_owned()),
                erased: Some(erased),
            })
        );
    }

    #[test]
    fn versions_rise_per_collection_through_tombstones_and_forgets() {
        let (_root, journal) = journal();
        let first = journal
            .set_synced_note(COLLECTION, NAME, Some(BODY), None)
            .unwrap();
        let other = journal
            .set_synced_note(COLLECTION, OTHER_NAME, Some(BODY), None)
            .unwrap();
        let tombstone = journal
            .set_synced_note(COLLECTION, NAME, None, None)
            .unwrap();
        let erased = journal
            .erase_synced_note(COLLECTION, &scope(), OTHER_NAME, None)
            .unwrap();

        let notes = journal.synced_notes(COLLECTION, first).unwrap();

        assert_eq!([first, other, tombstone, erased], [1, 2, 3, 4]);
        assert!(!notes[0].forgotten());
        assert!(notes[1].forgotten());
        assert_eq!(journal.synced_notes(COLLECTION, erased).unwrap(), []);
    }

    #[test]
    fn an_answer_is_kept_for_its_own_change_until_pruned() {
        let (_root, journal) = journal();
        let applied = op(BODY);
        let version = journal
            .set_synced_note(COLLECTION, NAME, Some(BODY), Some((&applied, true)))
            .unwrap();

        let recorded = journal.applied_answer(NODE, OP, &applied.digest).unwrap();
        let other_change = journal.applied_answer(NODE, OP, &body_hash(EDIT)).unwrap();
        journal.prune_applied(NODE, OP + 1).unwrap();

        assert_eq!(recorded, Some(Some(version)));
        assert_eq!(other_change, None);
        assert_eq!(
            journal.applied_answer(NODE, OP, &applied.digest).unwrap(),
            None
        );
    }

    #[test]
    fn a_conflict_sibling_answers_its_change_with_no_version() {
        let (_root, journal) = journal();
        let applied = op(BODY);

        journal
            .set_synced_note(COLLECTION, OTHER_NAME, Some(BODY), Some((&applied, false)))
            .unwrap();

        assert_eq!(
            journal.applied_answer(NODE, OP, &applied.digest).unwrap(),
            Some(None)
        );
    }

    #[test]
    fn a_machine_never_shares_a_collection_it_accepted_or_the_reverse() {
        let (_root, journal) = journal();
        let (_other_root, other) = self::journal();
        journal
            .accept_collection(COLLECTION, HUB, CREATED_MS)
            .unwrap();
        other.add_sync_member(COLLECTION, NODE).unwrap();

        assert_eq!(
            journal.add_sync_member(COLLECTION, NODE).unwrap(),
            Membership::OtherRole
        );
        assert_eq!(
            other
                .accept_collection(COLLECTION, HUB, CREATED_MS)
                .unwrap(),
            Membership::OtherRole
        );
    }

    #[test_case(HUB, 1 ; "the_same_hub_again_resumes")]
    #[test_case(OTHER_HUB, 0 ; "another_hub_starts_afresh")]
    fn leaving_keeps_the_mirror_for_the_same_hub(hub: &str, kept: usize) {
        let (_root, journal) = journal();
        journal
            .accept_collection(COLLECTION, HUB, CREATED_MS)
            .unwrap();
        journal.queue_change(COLLECTION, &put(None, BODY)).unwrap();
        journal
            .set_mirrored(
                COLLECTION,
                NAME,
                &Mirrored {
                    version: 2,
                    hash: Some(body_hash(BODY)),
                },
            )
            .unwrap();

        assert!(journal.leave_collection(COLLECTION).unwrap());
        assert!(!journal.mirrors(COLLECTION).unwrap());
        assert_eq!(
            journal
                .accept_collection(COLLECTION, hub, CREATED_MS)
                .unwrap(),
            Membership::Changed
        );

        assert_eq!(journal.outbox(COLLECTION).unwrap().len(), kept);
        assert_eq!(journal.mirrored(COLLECTION).unwrap().len(), kept);
    }

    #[test]
    fn a_mirror_never_goes_back_to_an_older_version() {
        let (_root, journal) = journal();
        let mirrored = |version| Mirrored {
            version,
            hash: None,
        };
        journal
            .set_mirrored(COLLECTION, NAME, &mirrored(5))
            .unwrap();

        let older = journal
            .set_mirrored(COLLECTION, NAME, &mirrored(3))
            .unwrap();

        assert!(!older);
        assert_eq!(journal.mirrored(COLLECTION).unwrap()[NAME], mirrored(5));
    }

    #[test]
    fn a_change_never_sent_is_replaced_and_one_sent_is_followed() {
        let (_root, journal) = journal();
        let first = journal
            .queue_change(COLLECTION, &put(Some(1), BODY))
            .unwrap();
        let replaced = journal
            .queue_change(COLLECTION, &put(Some(1), EDIT))
            .unwrap();
        journal.mark_sent(first).unwrap();

        let followed = journal
            .queue_change(COLLECTION, &put(Some(1), BODY))
            .unwrap();

        assert_eq!(first, replaced);
        assert!(followed > first);
        assert_eq!(journal.outbox(COLLECTION).unwrap().len(), 2);
    }

    #[test]
    fn a_note_forgotten_then_written_again_queues_both_in_order() {
        let (_root, journal) = journal();
        journal
            .accept_collection(COLLECTION, HUB, CREATED_MS)
            .unwrap();
        journal
            .set_mirrored(
                COLLECTION,
                NAME,
                &Mirrored {
                    version: 3,
                    hash: Some(body_hash(BODY)),
                },
            )
            .unwrap();
        journal
            .append(&scope(), note(), &EntryOrigin::External, || Ok(()))
            .unwrap();
        journal.forget(&scope(), NAME, || Ok(())).unwrap();

        journal.queue_forget(COLLECTION, &scope(), NAME).unwrap();
        journal
            .queue_change(COLLECTION, &put(Some(3), EDIT))
            .unwrap();
        let outbox = journal.outbox(COLLECTION).unwrap();
        let forget = outbox[0].id;
        journal.answer(forget, true, Some(4)).unwrap();

        assert!(outbox[0].forget && !outbox[1].forget);
        assert!(journal.forgotten(&scope()).unwrap().is_empty());
        assert_eq!(
            journal.mirrored(COLLECTION).unwrap()[NAME],
            Mirrored {
                version: 4,
                hash: None
            }
        );
        assert_eq!(journal.outbox(COLLECTION).unwrap()[0].base, Some(4));
    }

    #[test_case(true, Some(6), Mirrored { version: 6, hash: Some(body_hash(BODY)) }, Some(6) ; "taken_moves_later_changes_to_its_version")]
    #[test_case(true, None, Mirrored { version: 2, hash: Some(body_hash(BODY)) }, Some(2) ; "kept_beside_leaves_the_version")]
    #[test_case(false, None, Mirrored { version: 2, hash: None }, Some(2) ; "refused_changes_no_mirror")]
    fn an_answer_settles_its_change_in_one_step(
        applied: bool,
        answer: Option<u64>,
        mirrored: Mirrored,
        later_base: Option<u64>,
    ) {
        let (_root, journal) = journal();
        journal
            .set_mirrored(
                COLLECTION,
                NAME,
                &Mirrored {
                    version: 2,
                    hash: None,
                },
            )
            .unwrap();
        let sent = journal
            .queue_change(COLLECTION, &put(Some(2), BODY))
            .unwrap();
        journal.mark_sent(sent).unwrap();
        journal
            .queue_change(COLLECTION, &put(Some(2), EDIT))
            .unwrap();

        journal.answer(sent, applied, answer).unwrap();
        journal.answer(sent, applied, answer).unwrap();

        assert_eq!(journal.mirrored(COLLECTION).unwrap()[NAME], mirrored);
        let outbox = journal.outbox(COLLECTION).unwrap();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0].base, later_base);
    }

    #[test]
    fn a_refused_forget_stays_done_here() {
        let (_root, journal) = journal();
        journal
            .accept_collection(COLLECTION, HUB, CREATED_MS)
            .unwrap();
        journal
            .set_mirrored(
                COLLECTION,
                NAME,
                &Mirrored {
                    version: 3,
                    hash: Some(body_hash(BODY)),
                },
            )
            .unwrap();
        journal
            .append(&scope(), note(), &EntryOrigin::External, || Ok(()))
            .unwrap();
        journal.forget(&scope(), NAME, || Ok(())).unwrap();
        journal.queue_forget(COLLECTION, &scope(), NAME).unwrap();
        let forget = journal.outbox(COLLECTION).unwrap()[0].id;

        journal.answer(forget, false, None).unwrap();

        assert_eq!(
            journal.mirrored(COLLECTION).unwrap()[NAME],
            Mirrored {
                version: 3,
                hash: None
            }
        );
        assert!(journal.outbox(COLLECTION).unwrap().is_empty());
    }

    #[test]
    fn a_forget_applied_here_drops_the_edits_queued_over_what_it_erased() {
        let (_root, journal) = journal();
        journal
            .accept_collection(COLLECTION, HUB, CREATED_MS)
            .unwrap();
        journal
            .queue_change(COLLECTION, &put(Some(2), EDIT))
            .unwrap();
        journal
            .append(&scope(), note(), &EntryOrigin::External, || Ok(()))
            .unwrap();
        journal.forget(&scope(), NAME, || Ok(())).unwrap();

        journal.erased_here(COLLECTION, &scope(), NAME, 5).unwrap();

        assert!(journal.outbox(COLLECTION).unwrap().is_empty());
        assert!(journal.forgotten(&scope()).unwrap().is_empty());
        assert!(!journal.forgetting(COLLECTION, &scope(), NAME).unwrap());
        assert_eq!(journal.mirrored(COLLECTION).unwrap()[NAME].version, 5);
    }

    #[test]
    fn the_outbox_low_never_goes_back_once_rows_are_answered() {
        let (_root, journal) = journal();
        let first = journal.queue_change(COLLECTION, &put(None, BODY)).unwrap();
        journal.mark_sent(first).unwrap();
        let second = journal.queue_change(COLLECTION, &put(None, EDIT)).unwrap();

        let low = journal.outbox_low().unwrap();
        journal.answer(first, true, Some(1)).unwrap();
        journal.answer(second, true, Some(2)).unwrap();

        assert_eq!(low, first);
        assert_eq!(journal.outbox_low().unwrap(), second + 1);
        assert_eq!(
            journal
                .queue_change(COLLECTION, &put(Some(2), BODY))
                .unwrap(),
            second + 1
        );
        assert_eq!(journal.outbox_bytes(COLLECTION).unwrap(), BODY.len() as u64);
    }

    #[test]
    fn dropping_a_node_drops_its_memberships_and_answers() {
        let (_root, journal) = journal();
        journal.add_sync_member(COLLECTION, NODE).unwrap();
        let applied = op(BODY);
        journal.record_applied(&applied, None).unwrap();

        journal.drop_sync_node(NODE).unwrap();

        assert_eq!(journal.sync_memberships(NODE).unwrap(), BTreeSet::new());
        assert_eq!(
            journal.applied_answer(NODE, OP, &applied.digest).unwrap(),
            None
        );
    }
}
