use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{Binding, HistoryError, Retention, Snapshot, sessions};
use crate::id::SessionId;
use crate::sessions::{SessionDatabase, from_i64, to_i64};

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

pub fn apply(
    db: &mut SessionDatabase,
    binding: &Binding,
    snapshot: &Snapshot,
    resnapshot_after: Option<u64>,
) -> Result<Apply, HistoryError> {
    if binding != &snapshot.binding {
        return Err(HistoryError::Binding);
    }
    let scope = binding.scope(db)?;
    let payload = snapshot.encode()?;
    let id = snapshot.session.as_bytes();
    let transaction = db
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = transaction.query_row(
        "SELECT revision, generation, payload IS ?3, deleted FROM computer_archives WHERE scope = ?1 AND session_id = ?2",
        params![scope, id, payload],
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
    if resnapshot_after.map_or(snapshot.revision != after + 1, |base| base != after) {
        return Ok(Apply::Resnapshot { after });
    }
    let bytes: i64 = transaction.query_row(
        "SELECT coalesce(sum(length(payload)), 0) FROM computer_archives WHERE scope = ?1 AND session_id <> ?2",
        params![scope, id], |row| row.get(0),
    )?;
    if bytes > MAX_ARCHIVE_BYTES - to_i64(payload.len(), "archive bytes")? {
        return Err(HistoryError::Limit);
    }
    transaction.execute(
        "UPDATE computer_archives SET revision = ?3, generation = ?4, payload = ?5, incomplete = 0
         WHERE scope = ?1 AND session_id = ?2 AND deleted = 0",
        params![
            scope,
            id,
            to_i64(snapshot.revision, REVISION)?,
            to_i64(snapshot.generation, GENERATION)?,
            payload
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
        "SELECT payload, incomplete FROM computer_archives WHERE scope = ?1 AND session_id = ?2 AND payload IS NOT NULL",
        params![binding.scope(db)?, id.as_bytes()],
        |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get(1)?)),
    ).optional()?;
    let Some((bytes, incomplete)) = data else {
        return Ok(None);
    };
    let snapshot = Snapshot::decode(&bytes)?;
    if snapshot.binding != *binding || snapshot.session != id {
        return Err(HistoryError::Binding);
    }
    Ok(Some(Archive {
        incomplete: incomplete || snapshot.items.iter().any(|item| item.missing_media),
        snapshot,
    }))
}

pub fn archived_sessions(
    db: &SessionDatabase,
    binding: &Binding,
    after: Option<SessionId>,
) -> Result<Vec<SessionId>, HistoryError> {
    sessions(
        db,
        binding,
        after,
        "SELECT session_id FROM computer_archives WHERE scope = ?1 AND payload IS NOT NULL
         AND session_id > coalesce(?2, X'') ORDER BY session_id LIMIT ?3",
    )
}

pub fn mark_incomplete(db: &SessionDatabase, binding: &Binding) -> Result<usize, HistoryError> {
    Ok(db.connection().execute(
        "UPDATE computer_archives SET incomplete = 1 WHERE scope = ?1 AND payload IS NOT NULL AND incomplete = 0",
        [binding.scope(db)?],
    )?)
}

pub fn delete(db: &SessionDatabase, binding: &Binding, id: SessionId) -> Result<(), HistoryError> {
    db.connection().execute(
        "UPDATE computer_archives SET payload = NULL, incomplete = 0, revision = 0, generation = 0, deleted = 1
         WHERE scope = ?1 AND session_id = ?2",
        params![binding.scope(db)?, id.as_bytes()],
    )?;
    Ok(())
}
