use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{Binding, HistoryError, PAGE, Retention, SCOPE_BYTES, Snapshot};
use crate::id::{ComputerId, NodeId, SessionId};
use crate::sessions::{SessionDatabase, from_i64, id_from_row, to_i64};

const MAX_ARCHIVES: i64 = 4096;
const MAX_ARCHIVE_BYTES: i64 = 256 * 1024 * 1024;
const REVISION: &str = "computer_archives.revision";
const GENERATION: &str = "computer_archives.generation";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Apply {
    Ack,
    Resnapshot { after: u64 },
    Deleted,
}

pub struct Archive {
    pub snapshot: Snapshot,
    /// Whether the computer may hold newer messages than `snapshot`.
    pub incomplete: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ArchiveEntry {
    pub enrollment: u64,
    pub session: SessionId,
    pub title: String,
    pub model: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub turns: u64,
    pub pinned: bool,
    pub incomplete: bool,
}

pub fn authorized(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
) -> Result<bool, HistoryError> {
    Ok(db.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM computer_archives WHERE scope = ?1 AND session_id = ?2 AND deleted = 0)",
        params![binding.scope(db)?, id.as_bytes()],
        |row| row.get(0),
    )?)
}

/// Whether the owner deleted the archive of `id`, so the computer must stop sending it.
pub fn deleted(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
) -> Result<bool, HistoryError> {
    Ok(db.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM computer_archives WHERE scope = ?1 AND session_id = ?2 AND deleted = 1)",
        params![binding.scope(db)?, id.as_bytes()],
        |row| row.get(0),
    )?)
}

pub fn authorize_archive(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
    retention: Retention,
) -> Result<(), HistoryError> {
    if retention != Retention::Hub {
        return Err(HistoryError::Private);
    }
    let inserted = db.connection().execute(
        "INSERT INTO computer_archives(scope, session_id, revision, generation)
         SELECT ?1, ?2, 0, 0 WHERE (SELECT count(*) FROM computer_archives WHERE scope = ?1 AND deleted = 0) < ?3
         ON CONFLICT(scope, session_id) DO NOTHING",
        params![binding.scope(db)?, id.as_bytes(), MAX_ARCHIVES],
    )?;
    if inserted == 0 {
        return Err(HistoryError::Conflict);
    }
    Ok(())
}

/// Saves `snapshot`, which was made from the archive's revision `base`.
pub fn apply(
    db: &mut SessionDatabase,
    binding: &Binding,
    snapshot: &Snapshot,
    base: u64,
) -> Result<Apply, HistoryError> {
    if binding != &snapshot.binding {
        return Err(HistoryError::Binding);
    }
    let scope = binding.scope(db)?;
    let (summary, items) = snapshot.store()?;
    let id = snapshot.session.as_bytes();
    let transaction = db
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = transaction.query_row(
        "SELECT revision, generation, summary IS ?3 AND items IS ?4, deleted FROM computer_archives WHERE scope = ?1 AND session_id = ?2",
        params![scope, id, summary, items],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, bool>(2)?, row.get::<_, bool>(3)?)),
    ).optional()?;
    let after = match previous {
        None => return Err(HistoryError::Private),
        Some((_, _, _, true)) => return Ok(Apply::Deleted),
        Some((_, _, true, _)) => return Ok(Apply::Ack),
        Some((revision, generation, _, _)) => {
            let revision = from_i64(revision, REVISION)?;
            if snapshot.revision <= revision
                || snapshot.generation < from_i64(generation, GENERATION)?
            {
                return Err(HistoryError::Conflict);
            }
            revision
        }
    };
    if base != after {
        return Ok(Apply::Resnapshot { after });
    }
    let bytes: i64 = transaction.query_row(
        "SELECT coalesce(sum(length(items)), 0) FROM computer_archives WHERE scope = ?1 AND session_id <> ?2",
        params![scope, id], |row| row.get(0),
    )?;
    if bytes > MAX_ARCHIVE_BYTES - to_i64(items.len(), "archive bytes")? {
        return Err(HistoryError::Limit);
    }
    transaction.execute(
        "UPDATE computer_archives SET revision = ?3, generation = ?4, summary = ?5, items = ?6, incomplete = 0
         WHERE scope = ?1 AND session_id = ?2 AND deleted = 0",
        params![
            scope,
            id,
            to_i64(snapshot.revision, REVISION)?,
            to_i64(snapshot.generation, GENERATION)?,
            summary,
            items
        ],
    )?;
    transaction.commit()?;
    Ok(Apply::Ack)
}

pub fn archive(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
) -> Result<Option<Archive>, HistoryError> {
    let data = db.connection().query_row(
        "SELECT summary, items, incomplete FROM computer_archives WHERE scope = ?1 AND session_id = ?2 AND items IS NOT NULL",
        params![binding.scope(db)?, id.as_bytes()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?, row.get(2)?)),
    ).optional()?;
    let Some((summary, items, incomplete)) = data else {
        return Ok(None);
    };
    let snapshot = Snapshot::load(&summary, &items)?;
    if snapshot.binding != *binding || snapshot.session != id {
        return Err(HistoryError::Binding);
    }
    Ok(Some(Archive {
        snapshot,
        incomplete,
    }))
}

/// Each computer that `hub` keeps an archive of, with the machine it is or was on.
pub fn kept_computers(
    db: &SessionDatabase,
    hub: NodeId,
) -> Result<Vec<(NodeId, ComputerId)>, HistoryError> {
    let [first, last] = scopes(hub.as_bytes().to_vec());
    let mut statement = db.connection().prepare(
        "SELECT DISTINCT substr(scope, 17, 16), substr(scope, 33, 16) FROM computer_archives
         WHERE scope BETWEEN ?1 AND ?2 AND items IS NOT NULL",
    )?;
    let mut rows = statement.query(params![first, last])?;
    let mut computers = Vec::new();
    while let Some(row) = rows.next()? {
        computers.push((id_from_row(row, 0)?, id_from_row(row, 1)?));
    }
    Ok(computers)
}

/// The least and the greatest scope that start with `prefix`.
fn scopes(prefix: Vec<u8>) -> [Vec<u8>; 2] {
    let mut last = prefix.clone();
    last.resize(SCOPE_BYTES, u8::MAX);
    [prefix, last]
}

/// Every page of [`archives`].
pub fn every_archive(
    db: &SessionDatabase,
    hub: NodeId,
    host: NodeId,
    computer: ComputerId,
) -> Result<Vec<ArchiveEntry>, HistoryError> {
    let mut entries: Vec<ArchiveEntry> = Vec::new();
    loop {
        let before = entries.last().map(|entry| entry.session);
        let page = archives(db, hub, host, computer, before)?;
        if page.is_empty() {
            return Ok(entries);
        }
        entries.extend(page);
    }
}

/// The archives of every enrollment of `computer`, newest first, a page at a time.
pub fn archives(
    db: &SessionDatabase,
    hub: NodeId,
    host: NodeId,
    computer: ComputerId,
    before: Option<SessionId>,
) -> Result<Vec<ArchiveEntry>, HistoryError> {
    let [first, last] = scopes(
        [
            hub.as_bytes().as_slice(),
            host.as_bytes(),
            computer.as_bytes(),
        ]
        .concat(),
    );
    let mut statement = db.connection().prepare(
        "SELECT session_id, substr(scope, ?1), summary ->> '$.title', summary ->> '$.model', summary ->> '$.created_at',
                summary ->> '$.updated_at', summary ->> '$.turns', summary ->> '$.pinned', incomplete
         FROM computer_archives
         WHERE scope BETWEEN ?2 AND ?3 AND items IS NOT NULL AND (?4 IS NULL OR session_id < ?4)
         ORDER BY session_id DESC LIMIT ?5",
    )?;
    let enrollment = to_i64(first.len() + 1, "scope")?;
    let before = before.as_ref().map(SessionId::as_bytes);
    let mut rows = statement.query(params![enrollment, first, last, before, PAGE])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        entries.push(ArchiveEntry {
            session: id_from_row(row, 0)?,
            enrollment: u64::from_be_bytes(row.get(1)?),
            title: row.get(2)?,
            model: row.get(3)?,
            created_at: from_i64(row.get(4)?, "created_at")?,
            updated_at: from_i64(row.get(5)?, "updated_at")?,
            turns: from_i64(row.get(6)?, "turns")?,
            pinned: row.get(7)?,
            incomplete: row.get(8)?,
        });
    }
    Ok(entries)
}

/// Notes that the computer may hold newer messages of `id` than its archive.
pub fn mark_incomplete(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
) -> Result<(), HistoryError> {
    db.connection().execute(
        "UPDATE computer_archives SET incomplete = 1
         WHERE scope = ?1 AND session_id = ?2 AND items IS NOT NULL",
        params![binding.scope(db)?, id.as_bytes()],
    )?;
    Ok(())
}

pub fn any_incomplete(db: &SessionDatabase, binding: &Binding) -> Result<bool, HistoryError> {
    Ok(db.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM computer_archives WHERE scope = ?1 AND incomplete = 1)",
        [binding.scope(db)?],
        |row| row.get(0),
    )?)
}

/// Notes that the computer has nothing newer than its archives.
pub fn mark_complete(db: &SessionDatabase, binding: &Binding) -> Result<(), HistoryError> {
    db.connection().execute(
        "UPDATE computer_archives SET incomplete = 0 WHERE scope = ?1 AND incomplete = 1",
        [binding.scope(db)?],
    )?;
    Ok(())
}

/// Forgets that `id` may be archived, unless its archive already holds something.
pub fn retract(db: &SessionDatabase, binding: &Binding, id: SessionId) -> Result<(), HistoryError> {
    db.connection().execute(
        "DELETE FROM computer_archives
         WHERE scope = ?1 AND session_id = ?2 AND items IS NULL AND deleted = 0",
        params![binding.scope(db)?, id.as_bytes()],
    )?;
    Ok(())
}

pub fn delete(db: &SessionDatabase, binding: &Binding, id: SessionId) -> Result<(), HistoryError> {
    db.connection().execute(
        "UPDATE computer_archives SET summary = NULL, items = NULL, incomplete = 0, revision = 0, generation = 0, deleted = 1
         WHERE scope = ?1 AND session_id = ?2",
        params![binding.scope(db)?, id.as_bytes()],
    )?;
    Ok(())
}
