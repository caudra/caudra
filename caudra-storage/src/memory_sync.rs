//! What keeps a global memory collection in step between a hub and the nodes
//! linked to it. The note files stay the truth on every machine; these rows
//! only say which version of each note a machine holds or sent.
//!
//! On the hub: the nodes each collection is shared with, the collection's
//! version sequence, the version and text of each note as last synced, and
//! the Forgets each member still has to apply. On a node: the collections it
//! accepted and from which hub, the collections its hubs offer it, the
//! version of each mirrored note, and the changes it has yet to send.
//!
//! The journal marks a note of a synced collection that was deleted on
//! purpose, or forgotten, so the sync tells those from a file that went
//! missing, which it restores.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{OptionalExtension, Transaction, params};

use crate::memory_collections::Collection;
use crate::memory_journal::{MemoryJournal, MemoryJournalError, row_u64};

const ADD_MEMBER_OPERATION: &str = "memory sync add member";
const REMOVE_MEMBER_OPERATION: &str = "memory sync remove member";
const DROP_NODE_OPERATION: &str = "memory sync drop node";
const SET_NOTE_OPERATION: &str = "memory sync set note";
const REMOVE_NOTE_OPERATION: &str = "memory sync remove note";
const ADD_FORGET_OPERATION: &str = "memory sync add forget";
const ACK_FORGET_OPERATION: &str = "memory sync ack forget";
const ACCEPT_OPERATION: &str = "memory sync accept";
const LEAVE_OPERATION: &str = "memory sync leave";
const OFFERS_OPERATION: &str = "memory sync offers";
const MIRROR_OPERATION: &str = "memory sync mirror";
const QUEUE_OPERATION: &str = "memory sync queue";
const SENT_OPERATION: &str = "memory sync sent";
const CLEAR_FORGOTTEN_OPERATION: &str = "memory sync clear forgotten";
const VERSION_FIELD: &str = "synced version";
const ID_FIELD: &str = "sync row id";
/// Holds for a collection `?1` this machine syncs: one it accepted from a
/// hub, or one it shares with a node.
const SYNCED: &str = "(EXISTS (SELECT 1 FROM memory_sync_accepted WHERE collection = ?1) \
     OR EXISTS (SELECT 1 FROM memory_sync_members WHERE collection = ?1))";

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
    PRIMARY KEY(collection, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_forgets (
    id         INTEGER PRIMARY KEY,
    collection TEXT NOT NULL,
    name       TEXT NOT NULL,
    node       TEXT NOT NULL
) STRICT;
CREATE TABLE memory_sync_accepted (
    collection  TEXT PRIMARY KEY,
    hub         TEXT NOT NULL,
    accepted_ms INTEGER NOT NULL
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
    hash       BLOB NOT NULL CHECK(length(hash) = 32),
    PRIMARY KEY(collection, name)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_outbox (
    id         INTEGER PRIMARY KEY,
    collection TEXT NOT NULL,
    name       TEXT NOT NULL,
    base       INTEGER,
    body       TEXT,
    forget     INTEGER NOT NULL DEFAULT 0 CHECK(forget IN (0, 1)),
    UNIQUE(collection, name)
) STRICT;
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

/// One note as the hub last synced it: `body` is `None` for a tombstone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedNote {
    pub name: String,
    pub version: u64,
    pub body: Option<String>,
}

/// A Forget a member has yet to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingForget {
    pub id: u64,
    pub collection: String,
    pub name: String,
}

/// A change a node has yet to send: an edit, or a delete when `body` is
/// `None`, made over the version `base`, or a Forget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub id: u64,
    pub name: String,
    pub base: Option<u64>,
    pub body: Option<String>,
    pub forget: bool,
}

/// What a node mirrors of one note: the hub's version and the hash of its
/// text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mirrored {
    pub version: u64,
    pub hash: [u8; 32],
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

fn version(value: u64) -> Result<i64, MemoryJournalError> {
    i64::try_from(value).map_err(|_| MemoryJournalError::Invalid {
        field: VERSION_FIELD,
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

    /// Shares `collection` with `node`. False when it was already.
    pub fn add_sync_member(
        &self,
        collection: &str,
        node: &str,
    ) -> Result<bool, MemoryJournalError> {
        Ok(self.write_one(
            ADD_MEMBER_OPERATION,
            "INSERT INTO memory_sync_members (collection, node) VALUES (?1, ?2) \
             ON CONFLICT(collection, node) DO NOTHING",
            params![collection, node],
        )? > 0)
    }

    /// Stops sharing `collection` with `node`, which then owes it no
    /// Forget. False when it was not shared.
    pub fn remove_sync_member(
        &self,
        collection: &str,
        node: &str,
    ) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(REMOVE_MEMBER_OPERATION)?;
        let removed = transaction.execute(
            "DELETE FROM memory_sync_members WHERE collection = ?1 AND node = ?2",
            params![collection, node],
        )?;
        transaction.execute(
            "DELETE FROM memory_sync_forgets WHERE collection = ?1 AND node = ?2",
            params![collection, node],
        )?;
        transaction.commit()?;
        Ok(removed > 0)
    }

    /// Drops every membership of `node` and every Forget it owes, as its
    /// revocation does.
    pub fn drop_sync_node(&self, node: &str) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(DROP_NODE_OPERATION)?;
        transaction.execute("DELETE FROM memory_sync_members WHERE node = ?1", [node])?;
        transaction.execute("DELETE FROM memory_sync_forgets WHERE node = ?1", [node])?;
        transaction.commit()?;
        Ok(())
    }

    /// Every note of `collection` the hub synced with a version above
    /// `after`: tombstones first, then notes, each oldest first.
    pub fn synced_notes(
        &self,
        collection: &str,
        after: u64,
    ) -> Result<Vec<SyncedNote>, MemoryJournalError> {
        self.sync_rows(
            "SELECT name, version, body FROM memory_sync_notes \
             WHERE collection = ?1 AND version > ?2 ORDER BY body IS NOT NULL, version",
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
                "SELECT name, version, body FROM memory_sync_notes \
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
    /// `None`, and answers that version.
    pub fn set_synced_note(
        &self,
        collection: &str,
        name: &str,
        body: Option<&str>,
    ) -> Result<u64, MemoryJournalError> {
        let transaction = self.begin_write(SET_NOTE_OPERATION)?;
        let next = transaction.query_row_and_then(
            "INSERT INTO memory_sync_heads (collection, version) VALUES (?1, 1) \
             ON CONFLICT(collection) DO UPDATE SET version = version + 1 RETURNING version",
            [collection],
            |row| row_u64(row, 0, VERSION_FIELD),
        )?;
        transaction.execute(
            "INSERT INTO memory_sync_notes (collection, name, version, body) \
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(collection, name) \
             DO UPDATE SET version = excluded.version, body = excluded.body",
            params![collection, name, version(next)?, body],
        )?;
        transaction.commit()?;
        Ok(next)
    }

    /// Forgets note `name` of `collection` on the hub: its synced row goes,
    /// and each of `members` owes a Forget until it acknowledges it.
    pub fn forget_synced_note(
        &self,
        collection: &str,
        name: &str,
        members: &BTreeSet<String>,
    ) -> Result<(), MemoryJournalError> {
        let transaction = self.begin_write(ADD_FORGET_OPERATION)?;
        transaction.execute(
            "DELETE FROM memory_sync_notes WHERE collection = ?1 AND name = ?2",
            params![collection, name],
        )?;
        for node in members {
            transaction.execute(
                "INSERT INTO memory_sync_forgets (collection, name, node) VALUES (?1, ?2, ?3)",
                params![collection, name, node],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// The Forgets `node` owes for `collections`, oldest first.
    pub fn pending_forgets(
        &self,
        node: &str,
        collections: &BTreeSet<String>,
    ) -> Result<Vec<PendingForget>, MemoryJournalError> {
        let collections =
            serde_json::Value::from(collections.iter().map(String::as_str).collect::<Vec<_>>());
        self.sync_rows(
            "SELECT id, collection, name FROM memory_sync_forgets WHERE node = ?1 \
             AND collection IN (SELECT value FROM json_each(?2)) ORDER BY id",
            params![node, collections.to_string()],
            |row| {
                Ok(PendingForget {
                    id: row_u64(row, 0, ID_FIELD)?,
                    collection: row.get(1)?,
                    name: row.get(2)?,
                })
            },
        )
    }

    /// Whether `node` still owes the Forget of note `name`.
    pub fn owes_forget(
        &self,
        node: &str,
        collection: &str,
        name: &str,
    ) -> Result<bool, MemoryJournalError> {
        Ok(self
            .connection()
            .query_row(
                "SELECT 1 FROM memory_sync_forgets WHERE node = ?1 AND collection = ?2 \
                 AND name = ?3",
                params![node, collection, name],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Notes that `node` applied Forget `id`.
    pub fn ack_forget(&self, node: &str, id: u64) -> Result<(), MemoryJournalError> {
        self.write_one(
            ACK_FORGET_OPERATION,
            "DELETE FROM memory_sync_forgets WHERE id = ?1 AND node = ?2",
            params![version(id)?, node],
        )?;
        Ok(())
    }

    /// Removes note `name` of `collection` from the hub's synced rows, as a
    /// Forget does before anyone acknowledged it.
    pub fn drop_synced_note(&self, collection: &str, name: &str) -> Result<(), MemoryJournalError> {
        self.write_one(
            REMOVE_NOTE_OPERATION,
            "DELETE FROM memory_sync_notes WHERE collection = ?1 AND name = ?2",
            params![collection, name],
        )?;
        Ok(())
    }

    /// Accepts `collection` from hub `hub`, in place of any hub before.
    pub fn accept_collection(
        &self,
        collection: &str,
        hub: &str,
        now_ms: i64,
    ) -> Result<(), MemoryJournalError> {
        self.write_one(
            ACCEPT_OPERATION,
            "INSERT INTO memory_sync_accepted (collection, hub, accepted_ms) VALUES (?1, ?2, ?3) \
             ON CONFLICT(collection) DO UPDATE SET hub = excluded.hub, \
             accepted_ms = excluded.accepted_ms",
            params![collection, hub, now_ms],
        )?;
        Ok(())
    }

    /// Stops syncing `collection`: what this node mirrored and queued of it
    /// goes, and its notes stay. False when it was not accepted.
    pub fn leave_collection(&self, collection: &str) -> Result<bool, MemoryJournalError> {
        let transaction = self.begin_write(LEAVE_OPERATION)?;
        let left = transaction.execute(
            "DELETE FROM memory_sync_accepted WHERE collection = ?1",
            [collection],
        )?;
        for table in ["memory_sync_mirror", "memory_sync_outbox"] {
            transaction.execute(
                &format!("DELETE FROM {table} WHERE collection = ?1"),
                [collection],
            )?;
        }
        transaction.commit()?;
        Ok(left > 0)
    }

    /// Every accepted collection with the hub it was accepted from.
    pub fn accepted_collections(&self) -> Result<Vec<(String, String)>, MemoryJournalError> {
        self.sync_rows(
            "SELECT collection, hub FROM memory_sync_accepted ORDER BY collection",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Whether this node mirrors `collection` from a hub.
    pub fn mirrors(&self, collection: &str) -> Result<bool, MemoryJournalError> {
        Ok(self
            .connection()
            .query_row(
                "SELECT 1 FROM memory_sync_accepted WHERE collection = ?1",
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

    /// Records that this node holds `mirrored` of note `name`, or nothing
    /// of it when `None`.
    pub fn set_mirrored(
        &self,
        collection: &str,
        name: &str,
        mirrored: Option<Mirrored>,
    ) -> Result<(), MemoryJournalError> {
        match mirrored {
            Some(mirrored) => self.write_one(
                MIRROR_OPERATION,
                "INSERT INTO memory_sync_mirror (collection, name, version, hash) \
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT(collection, name) \
                 DO UPDATE SET version = excluded.version, hash = excluded.hash",
                params![collection, name, version(mirrored.version)?, mirrored.hash],
            )?,
            None => self.write_one(
                MIRROR_OPERATION,
                "DELETE FROM memory_sync_mirror WHERE collection = ?1 AND name = ?2",
                params![collection, name],
            )?,
        };
        Ok(())
    }

    /// Queues a change of note `name` to send, in place of one queued
    /// before, and answers its id.
    pub fn queue_change(
        &self,
        collection: &str,
        change: &Outgoing,
    ) -> Result<u64, MemoryJournalError> {
        let transaction = self.begin_write(QUEUE_OPERATION)?;
        transaction.execute(
            "DELETE FROM memory_sync_outbox WHERE collection = ?1 AND name = ?2",
            params![collection, change.name],
        )?;
        let base = change.base.map(version).transpose()?;
        let id = transaction.query_row_and_then(
            "INSERT INTO memory_sync_outbox (collection, name, base, body, forget) \
             VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
            params![collection, change.name, base, change.body, change.forget],
            |row| row_u64(row, 0, ID_FIELD),
        )?;
        transaction.commit()?;
        Ok(id)
    }

    /// The changes of `collection` this node has yet to send, oldest first.
    pub fn outbox(&self, collection: &str) -> Result<Vec<Outgoing>, MemoryJournalError> {
        self.sync_rows(
            "SELECT id, name, base, body, forget FROM memory_sync_outbox \
             WHERE collection = ?1 ORDER BY id",
            [collection],
            |row| {
                let base: Option<i64> = row.get(2)?;
                Ok(Outgoing {
                    id: row_u64(row, 0, ID_FIELD)?,
                    name: row.get(1)?,
                    base: base.and_then(|base| u64::try_from(base).ok()),
                    body: row.get(3)?,
                    forget: row.get(4)?,
                })
            },
        )
    }

    /// Drops queued change `id`, which the hub answered.
    pub fn sent(&self, id: u64) -> Result<(), MemoryJournalError> {
        self.write_one(
            SENT_OPERATION,
            "DELETE FROM memory_sync_outbox WHERE id = ?1",
            [version(id)?],
        )?;
        Ok(())
    }

    /// Drops whatever change of note `name` is queued, as a Forget of it does.
    pub fn unqueue(&self, collection: &str, name: &str) -> Result<(), MemoryJournalError> {
        self.write_one(
            SENT_OPERATION,
            "DELETE FROM memory_sync_outbox WHERE collection = ?1 AND name = ?2",
            params![collection, name],
        )?;
        Ok(())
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

    /// Notes that the sync took the Forget of note `name`.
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

fn synced_note(row: &rusqlite::Row<'_>) -> Result<SyncedNote, MemoryJournalError> {
    Ok(SyncedNote {
        name: row.get(0)?,
        version: row_u64(row, 1, VERSION_FIELD)?,
        body: row.get(2)?,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{Mirrored, Outgoing, SyncedNote};
    use crate::StateDir;
    use crate::memory_collections::Collection;
    use crate::memory_journal::{EntryOrigin, JournalChange, MemoryJournal, Provenance};

    const COLLECTION: &str = "work";
    const NAME: &str = "release.md";
    const BODY: &str = "# Release\nTag from main.";
    const HUB: &str = "hub-a";
    const NODE: &str = "node-a";
    const OTHER_NODE: &str = "node-b";
    const CREATED_MS: i64 = 1_000;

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

    #[test]
    fn forget_marks_a_synced_note_until_the_sync_takes_it() {
        let (_root, journal) = journal();
        journal.add_sync_member(COLLECTION, NODE).unwrap();
        journal
            .append(&scope(), note(), &EntryOrigin::External, || Ok(()))
            .unwrap();

        journal.forget(&scope(), NAME, || Ok(())).unwrap();
        let forgotten = journal.forgotten(&scope()).unwrap();
        journal.clear_forgotten(&scope(), NAME).unwrap();

        assert_eq!(forgotten, [NAME]);
        assert!(journal.forgotten(&scope()).unwrap().is_empty());
    }

    #[test]
    fn versions_rise_per_collection_and_tombstones_come_first() {
        let (_root, journal) = journal();
        let first = journal
            .set_synced_note(COLLECTION, NAME, Some(BODY))
            .unwrap();
        let other = journal
            .set_synced_note(COLLECTION, "other.md", Some(BODY))
            .unwrap();
        let tombstone = journal.set_synced_note(COLLECTION, NAME, None).unwrap();

        let notes = journal.synced_notes(COLLECTION, 0).unwrap();

        assert_eq!([first, other, tombstone], [1, 2, 3]);
        assert_eq!(
            notes,
            [
                SyncedNote {
                    name: NAME.to_owned(),
                    version: tombstone,
                    body: None
                },
                SyncedNote {
                    name: "other.md".to_owned(),
                    version: other,
                    body: Some(BODY.to_owned())
                },
            ]
        );
        assert_eq!(journal.synced_notes(COLLECTION, tombstone).unwrap(), []);
    }

    #[test]
    fn a_forget_waits_for_each_member_until_it_acknowledges_or_leaves() {
        let (_root, journal) = journal();
        journal
            .set_synced_note(COLLECTION, NAME, Some(BODY))
            .unwrap();
        let members = BTreeSet::from([NODE.to_owned(), OTHER_NODE.to_owned()]);
        let collections = BTreeSet::from([COLLECTION.to_owned()]);

        journal
            .forget_synced_note(COLLECTION, NAME, &members)
            .unwrap();
        let pending = journal.pending_forgets(NODE, &collections).unwrap();
        journal.ack_forget(NODE, pending[0].id).unwrap();
        journal.drop_sync_node(OTHER_NODE).unwrap();

        assert_eq!(journal.synced_note(COLLECTION, NAME).unwrap(), None);
        assert_eq!(pending.len(), 1);
        assert!(!journal.owes_forget(NODE, COLLECTION, NAME).unwrap());
        assert!(!journal.owes_forget(OTHER_NODE, COLLECTION, NAME).unwrap());
    }

    #[test]
    fn a_queued_change_replaces_the_one_before_and_leaving_drops_the_mirror() {
        let (_root, journal) = journal();
        journal
            .accept_collection(COLLECTION, HUB, CREATED_MS)
            .unwrap();
        let change = |base| Outgoing {
            id: 0,
            name: NAME.to_owned(),
            base,
            body: Some(BODY.to_owned()),
            forget: false,
        };
        journal.queue_change(COLLECTION, &change(None)).unwrap();
        let id = journal.queue_change(COLLECTION, &change(Some(2))).unwrap();
        journal
            .set_mirrored(
                COLLECTION,
                NAME,
                Some(Mirrored {
                    version: 2,
                    hash: [0; 32],
                }),
            )
            .unwrap();

        let outbox = journal.outbox(COLLECTION).unwrap();
        assert!(journal.leave_collection(COLLECTION).unwrap());

        assert_eq!(
            outbox,
            [Outgoing {
                id,
                ..change(Some(2))
            }]
        );
        assert!(journal.outbox(COLLECTION).unwrap().is_empty());
        assert!(journal.mirrored(COLLECTION).unwrap().is_empty());
        assert!(!journal.mirrors(COLLECTION).unwrap());
    }
}
