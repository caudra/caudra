//! Brings the index up to date with stored history, newest sessions first.
//! Short write transactions leave a pause between batches for session saves.
//!
//! A stream's cursor names the next ordinal to index and the id and size of
//! the last item indexed. While that item still sits where the cursor says,
//! the stream only grew and just the new items are indexed; anything else,
//! such as a full save renumbering the stream, re-indexes it from the start.

use std::collections::HashMap;
use std::fs::File;
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde_json::Value;

use super::extract::{call_id, classify, index_body, item_id};
use super::{
    CatchUp, HistoryKind, HistoryScope, INDEX_VERSION, MAIN_STREAM, damaged, readable, source,
    stored_payload,
};
use crate::id::{ItemId, SessionId};
use crate::sessions::{
    RuntimeRetry, SessionDatabase, SessionError, WriteTiming, from_i64_usize, id_from_row, to_i64,
};
use crate::{lock_until, try_exclusive_state_lock};

const BATCH_ITEMS: usize = 256;
/// For every 64 deletions, FTS5 merges 64 pages for each level of the index.
/// At this cost, a batch pays for one such merge at most.
const DELETE_COST: usize = 4;
const BATCH_TIME: Duration = Duration::from_millis(50);
/// A blocked save retries at least every 100 ms. A shorter pause can fall
/// entirely between two attempts.
const BATCH_PAUSE: Duration = Duration::from_millis(100);
/// How far before a batch a tool result looks for the call that named it.
const TOOL_CALL_LOOKBACK: usize = 64;
const CATCH_UP_OPERATION: &str = "history search catch-up";
const STATE_SCOPE: &str = "global";
const INDEX_VERSION_KEY: &str = "history_search.index_version";
/// Not a task slug. The note holds `write_version` in `last_bytes`; its
/// positive `indexed` makes older indexers drop it as a removed stream.
const SESSION_NOTE: &str = "\0session";
const ORDINAL_FIELD: &str = "history ordinal";
const CURSOR_FIELD: &str = "history search cursor";
const BUSY_TIMEOUT_PRAGMA: &str = "busy_timeout";
const INDEXER_LOCK_FILE: &str = "caudra.db.history-index.lock";
const OWNER_FILE_MODE: u32 = 0o600;

/// One stream of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamKey {
    session: SessionId,
    stream: String,
}

enum Work {
    Stream(StreamKey),
    Note(SessionId, i64),
}

struct Cursor {
    indexed: usize,
    last_item: Option<Vec<u8>>,
    last_bytes: Option<i64>,
}

struct Batch {
    deadline: Instant,
    remaining: usize,
    indexed: usize,
}

impl Batch {
    fn full(&self) -> bool {
        self.remaining == 0 || Instant::now() >= self.deadline
    }
}

struct Indexed {
    ordinal: usize,
    item: Option<ItemId>,
    bytes: i64,
}

impl SessionDatabase {
    /// Waits until `deadline` for this state directory's indexer. If the lock
    /// stays busy, reports what is pending in `scope` without writing. Otherwise
    /// tries at least one batch, even if the deadline has passed. Needs a
    /// writable connection.
    pub fn catch_up_history(
        &self,
        scope: &HistoryScope,
        deadline: Instant,
    ) -> Result<CatchUp, SessionError> {
        let indexing = self.lock_indexer(deadline)?;
        self.catch_up_then(indexing, scope, deadline, Ok)
    }

    /// Catches up like [`Self::catch_up_history`] and reads with `read` in the
    /// snapshot that shows how far the index came. `None` while the index is
    /// [behind](CatchUp::behind).
    pub fn read_caught_up<T>(
        &self,
        scope: &HistoryScope,
        deadline: Instant,
        read: impl FnOnce(&Self) -> Result<T, SessionError>,
    ) -> Result<Option<T>, SessionError> {
        let indexing = self.lock_indexer(deadline)?;
        self.catch_up_then(indexing, scope, deadline, |progress| {
            (!progress.behind).then(|| read(self)).transpose()
        })
    }

    /// A background pass returns `None` instead of waiting for a search or
    /// another background pass to finish indexing this state directory.
    pub fn catch_up_history_alone(
        &self,
        scope: &HistoryScope,
        deadline: Instant,
    ) -> Result<Option<CatchUp>, SessionError> {
        let Some(indexing) = self.lock_indexer(Instant::now())? else {
            return Ok(None);
        };
        self.catch_up_then(Some(indexing), scope, deadline, Ok)
            .map(Some)
    }

    fn lock_indexer(&self, wait_until: Instant) -> Result<Option<File>, SessionError> {
        let path = self.state_dir().path().join(INDEXER_LOCK_FILE);
        let attempt = || {
            let lock = try_exclusive_state_lock(&path, OWNER_FILE_MODE)?;
            #[cfg(test)]
            if lock.is_none()
                && let Some(waiting) = tests::WAITING_FOR_INDEXER.take()
            {
                let _ = waiting.send(());
            }
            Ok(lock)
        };
        Ok(lock_until(wait_until, attempt)?)
    }

    /// Indexes only with `indexing`, and holds it until `then` has its
    /// snapshot: another indexer could index a part of a rewritten
    /// conversation, which then looks as if it only grew.
    fn catch_up_then<T>(
        &self,
        indexing: Option<File>,
        scope: &HistoryScope,
        deadline: Instant,
        then: impl FnOnce(CatchUp) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        let connection = self.connection();
        let (indexed_items, finished) = if indexing.is_some() {
            let busy: i64 =
                connection.query_row(&format!("PRAGMA {BUSY_TIMEOUT_PRAGMA}"), [], |row| {
                    row.get(0)
                })?;
            connection.busy_timeout(Duration::ZERO)?;
            let progress = catch_up(connection, scope, deadline);
            connection.pragma_update(None, BUSY_TIMEOUT_PRAGMA, busy)?;
            progress?
        } else {
            (0, false)
        };
        let _snapshot = connection.unchecked_transaction()?;
        let pending = pending_sessions(connection, scope)?;
        drop(indexing);
        let mut behind = !finished && !pending.is_empty();
        for (session, _) in &pending {
            behind = behind || rewritten(connection, *session)?;
        }
        then(CatchUp {
            indexed_items,
            pending_sessions: pending.len(),
            behind,
        })
    }
}

/// The first batch runs even once `deadline` has passed, so a catch-up that
/// waited on a slow commit or a full rebuild still makes progress; the
/// batches after it stop at `deadline`. Returns how many items it indexed and
/// whether it got through every session that was pending when it began.
fn catch_up(
    connection: &Connection,
    scope: &HistoryScope,
    deadline: Instant,
) -> Result<(usize, bool), SessionError> {
    let mut first = true;
    let mut indexed_items = 0;
    let outcome = (|| {
        reset_index(connection, deadline, &mut first)?;
        let mut pending = pending_sessions(connection, scope)?.into_iter().peekable();
        let mut work = Vec::new();
        while (first || Instant::now() < deadline) && pending.peek().is_some() {
            let mut queued = 0;
            for (session, version) in pending.by_ref() {
                let before = work.len();
                changed_streams(connection, session, &mut work)?;
                queued += (work.len() - before).max(1);
                work.push(Work::Note(session, version));
                if queued >= BATCH_ITEMS || Instant::now() >= deadline {
                    break;
                }
            }
            while !work.is_empty() {
                let mut finished = 0;
                let progress = immediate(connection, deadline, &mut first, |transaction, until| {
                    if !index_current(transaction)? && !stamp_index(transaction)? {
                        return Ok(None);
                    }
                    batch(transaction, &work, &mut finished, until).map(Some)
                });
                match progress {
                    Ok(Some(items)) => {
                        indexed_items += items;
                        work.drain(..finished);
                    }
                    Ok(None) => return Ok(false),
                    Err(error) => {
                        let Some(Work::Stream(key)) = work.get(finished) else {
                            return Err(error);
                        };
                        // A transaction that met a damaged page can write nothing more.
                        readable::<()>(key.session, Err(error))?;
                        work.remove(finished);
                    }
                }
            }
        }
        Ok(pending.peek().is_none())
    })();
    match outcome {
        Ok(finished) => Ok((indexed_items, finished)),
        Err(SessionError::RuntimeDeadline { .. } | SessionError::RuntimeContention { .. }) => {
            Ok((indexed_items, false))
        }
        Err(error) => Err(error),
    }
}

/// Whether the main conversation changed in another way than by growing since
/// it was indexed, so that older messages may be missing.
fn rewritten(connection: &Connection, session: SessionId) -> Result<bool, SessionError> {
    let main = StreamKey {
        session,
        stream: MAIN_STREAM.to_owned(),
    };
    let position = readable(session, stream_position(connection, &main))?;
    Ok(position.is_some_and(|(_, start)| start.is_none()))
}

/// A `BEGIN IMMEDIATE` transaction retried while another writer holds the
/// lock. Unlike [`SessionDatabase::runtime_transaction`] it never discards a
/// finished batch because the deadline passed while it ran.
fn immediate<T>(
    connection: &Connection,
    deadline: Instant,
    first: &mut bool,
    mut write: impl FnMut(&Transaction<'_>, Instant) -> Result<T, SessionError>,
) -> Result<T, SessionError> {
    let wait = if *first {
        deadline.max(Instant::now() + BATCH_TIME)
    } else {
        if deadline.saturating_duration_since(Instant::now()) <= BATCH_PAUSE {
            return Err(SessionError::RuntimeDeadline {
                operation: CATCH_UP_OPERATION,
            });
        }
        thread::sleep(BATCH_PAUSE);
        deadline
    };
    let retry = RuntimeRetry::new(Some(wait), &|| false);
    let mut timing = WriteTiming::start(CATCH_UP_OPERATION, None);
    let value = retry.run(CATCH_UP_OPERATION, || {
        let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
        timing.acquired();
        let until = Instant::now() + BATCH_TIME;
        let value = write(
            &transaction,
            if *first { until } else { until.min(deadline) },
        )?;
        timing.committing();
        transaction.commit()?;
        Ok(value)
    })?;
    *first = false;
    Ok(value)
}

/// Whether the index was built by this [`INDEX_VERSION`].
fn index_current(connection: &Connection) -> Result<bool, SessionError> {
    let current: Option<String> = connection
        .query_row(
            "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
            params![STATE_SCOPE, INDEX_VERSION_KEY],
            |row| row.get(0),
        )
        .optional()?;
    Ok(current == Some(INDEX_VERSION.to_string()))
}

/// Invalidate old stream cursors and session notes together. The first
/// indexing batch stamps the version once no old cursor remains.
fn reset_index(
    connection: &Connection,
    deadline: Instant,
    first: &mut bool,
) -> Result<(), SessionError> {
    while (*first || Instant::now() < deadline) && !index_current(connection)? {
        let cursors = reset_candidates(connection)?;
        if cursors.is_empty() {
            break;
        }
        immediate(connection, deadline, first, |transaction, until| {
            if index_current(transaction)? {
                return Ok(());
            }
            let mut invalidate = transaction.prepare_cached(
                "UPDATE history_search_cursors SET last_bytes = NULL \
                 WHERE session_id = ?1 AND stream = ?2",
            )?;
            for key in &cursors {
                invalidate.execute(params![key.session.as_bytes().as_slice(), key.stream])?;
                if Instant::now() >= until {
                    break;
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Read past the invalidated prefix before taking the write lock.
fn reset_candidates(connection: &Connection) -> Result<Vec<StreamKey>, SessionError> {
    let mut statement = connection.prepare(
        "SELECT session_id, stream FROM history_search_cursors WHERE last_bytes IS NOT NULL LIMIT ?1",
    )?;
    let mut rows = statement.query([to_i64(BATCH_ITEMS, CURSOR_FIELD)?])?;
    let mut keys = Vec::new();
    while let Some(row) = rows.next()? {
        keys.push(StreamKey {
            session: id_from_row(row, 0)?,
            stream: row.get(1)?,
        });
    }
    Ok(keys)
}

/// An older indexer may have written a cursor since the last reset batch.
fn stamp_index(transaction: &Transaction<'_>) -> Result<bool, SessionError> {
    let stamped = transaction.execute(
        "INSERT INTO state (scope, key, value, updated_at) SELECT ?1, ?2, ?3, unixepoch() \
         WHERE NOT EXISTS (SELECT 1 FROM history_search_cursors WHERE last_bytes IS NOT NULL) \
         ON CONFLICT(scope, key) DO UPDATE SET \
             value = excluded.value, updated_at = excluded.updated_at",
        params![STATE_SCOPE, INDEX_VERSION_KEY, INDEX_VERSION.to_string()],
    )?;
    Ok(stamped != 0)
}

fn pending_sessions(
    connection: &Connection,
    scope: &HistoryScope,
) -> Result<Vec<(SessionId, i64)>, SessionError> {
    let (filter, mut values) = scope.filter();
    values.insert(0, SqlValue::Text(SESSION_NOTE.to_owned()));
    values.push(SqlValue::Integer(i64::from(!index_current(connection)?)));
    let mut statement = connection.prepare(&format!(
        "SELECT s.id, s.write_version FROM sessions s \
         LEFT JOIN history_search_cursors c ON c.session_id = s.id AND c.stream = ? \
         WHERE {filter} AND (? OR c.last_bytes IS NOT s.write_version) \
         ORDER BY s.updated_at DESC, s.id"
    ))?;
    let mut rows = statement.query(params_from_iter(values))?;
    let mut sessions = Vec::new();
    while let Some(row) = rows.next()? {
        sessions.push((id_from_row(row, 0)?, row.get(1)?));
    }
    Ok(sessions)
}

/// Include cursors for subagent streams that a save removed.
fn changed_streams(
    connection: &Connection,
    session: SessionId,
    work: &mut Vec<Work>,
) -> Result<(), SessionError> {
    let mut statement = connection.prepare_cached(
        "SELECT '' UNION SELECT subagent_id FROM subagent_streams WHERE session_id = ?1 \
         UNION SELECT stream FROM history_search_cursors WHERE session_id = ?1 AND stream <> ?2 \
         ORDER BY 1",
    )?;
    let mut rows = statement.query(params![session.as_bytes().as_slice(), SESSION_NOTE])?;
    while let Some(row) = rows.next()? {
        let key = StreamKey {
            session,
            stream: row.get(0)?,
        };
        let position = readable(session, stream_position(connection, &key))?;
        if position.is_some_and(|(count, start)| start != Some(count)) {
            work.push(Work::Stream(key));
        }
    }
    Ok(())
}

/// Apply each note with its last stream. Advance the queue only after commit,
/// since a busy transaction can retry the same work. An error belongs to the
/// work at `finished`.
fn batch(
    transaction: &Transaction<'_>,
    queue: &[Work],
    finished: &mut usize,
    deadline: Instant,
) -> Result<usize, SessionError> {
    let mut batch = Batch {
        deadline,
        remaining: BATCH_ITEMS,
        indexed: 0,
    };
    *finished = 0;
    for _ in 0..BATCH_ITEMS {
        if let Some(Work::Stream(key)) = queue.get(*finished) {
            if !index_stream(transaction, key, &mut batch)? {
                break;
            }
            *finished += 1;
        }
        if let Some(Work::Note(session, version)) = queue.get(*finished) {
            transaction
                .prepare_cached(
                    "INSERT INTO history_search_cursors (session_id, stream, indexed, last_bytes) \
                 SELECT id, ?2, 1, ?3 FROM sessions WHERE id = ?1 AND write_version = ?3 \
                 ON CONFLICT(session_id, stream) DO UPDATE SET last_bytes = excluded.last_bytes",
                )?
                .execute(params![
                    session.as_bytes().as_slice(),
                    SESSION_NOTE,
                    version
                ])?;
            *finished += 1;
        }
        if *finished == queue.len() || batch.full() {
            break;
        }
    }
    Ok(batch.indexed)
}

/// A scan is only a work list. Recheck each stream in its batch in case a
/// save or an older indexer moved the cursor. `None` means clear it first.
fn stream_position(
    connection: &Connection,
    key: &StreamKey,
) -> Result<(usize, Option<usize>), SessionError> {
    let session = key.session.as_bytes().as_slice();
    let source = source(&key.stream);
    let last: Option<i64> = connection
        .prepare_cached(&format!("SELECT max(ordinal) FROM {source}"))?
        .query_row(params![session, key.stream], |row| row.get(0))
        .map_err(damaged)?;
    let count = match last {
        Some(last) => from_i64_usize(last, ORDINAL_FIELD)? + 1,
        None => 0,
    };
    let cursor = connection
        .prepare_cached(
            "SELECT indexed, last_item, last_bytes FROM history_search_cursors \
             WHERE session_id = ?1 AND stream = ?2",
        )?
        .query_row(params![session, key.stream], |row| {
            Ok((row.get::<_, i64>(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?
        .map(|(indexed, last_item, last_bytes)| Cursor {
            // A damaged cursor lies past the end, so the stream is indexed again.
            indexed: usize::try_from(indexed).unwrap_or(usize::MAX),
            last_item,
            last_bytes,
        });
    let start = match &cursor {
        Some(cursor) if cursor.indexed <= count && extends(connection, key, cursor)? => {
            Some(cursor.indexed)
        }
        Some(_) => None,
        None => Some(0),
    };
    Ok((count, start))
}

fn index_stream(
    transaction: &Transaction<'_>,
    key: &StreamKey,
    batch: &mut Batch,
) -> Result<bool, SessionError> {
    let session = key.session.as_bytes().as_slice();
    let (count, start) = stream_position(transaction, key)?;
    if start.is_none() {
        // Undoing a rewrite between batches must not revive a cursor over a hole.
        transaction.execute(
            "UPDATE history_search_cursors SET last_bytes = NULL \
             WHERE session_id = ?1 AND stream = ?2 AND last_bytes IS NOT NULL",
            params![session, key.stream],
        )?;
        let mut delete = transaction.prepare_cached(
            "DELETE FROM history_search_docs WHERE doc = (SELECT doc FROM history_search_docs \
             WHERE session_id = ?1 AND stream = ?2 LIMIT 1)",
        )?;
        loop {
            if batch.remaining < DELETE_COST {
                return Ok(false);
            }
            if delete.execute(params![session, key.stream])? == 0 {
                break;
            }
            batch.remaining -= DELETE_COST;
            if batch.full() {
                return Ok(false);
            }
        }
    }
    let start = start.unwrap_or(0);
    let source = source(&key.stream);
    let mut statement = transaction.prepare(&format!(
        "SELECT ordinal, byte_count, payload FROM {source} AND ordinal >= ?3 \
         ORDER BY ordinal LIMIT ?4"
    ))?;
    let mut rows = statement.query(params![
        session,
        key.stream,
        to_i64(start, ORDINAL_FIELD)?,
        to_i64(batch.remaining, ORDINAL_FIELD)?
    ])?;
    let mut calls = HashMap::new();
    let mut last = None;
    while let Some(row) = rows.next().map_err(damaged)? {
        let ordinal = from_i64_usize(row.get(0)?, ORDINAL_FIELD)?;
        let bytes: i64 = row.get(1)?;
        let stored: Vec<u8> = row.get(2)?;
        let payload = readable(key.session, stored_payload(&stored))?;
        let item = payload.as_ref().and_then(item_id);
        if let (Some(payload), Some(item)) = (&payload, item) {
            index_item(transaction, key, start, ordinal, item, payload, &mut calls)?;
        }
        last = Some(Indexed {
            ordinal,
            item,
            bytes,
        });
        batch.indexed += 1;
        batch.remaining -= 1;
        if batch.full() {
            break;
        }
    }
    drop(rows);
    let next = last.as_ref().map_or(start, |last| last.ordinal + 1);
    match last {
        Some(last) => {
            transaction.execute(
                "INSERT INTO history_search_cursors \
                     (session_id, stream, indexed, last_item, last_bytes) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(session_id, stream) DO UPDATE SET indexed = excluded.indexed, \
                     last_item = excluded.last_item, last_bytes = excluded.last_bytes",
                params![
                    session,
                    key.stream,
                    to_i64(next, CURSOR_FIELD)?,
                    last.item.as_ref().map(|item| item.as_bytes().as_slice()),
                    last.bytes
                ],
            )?;
        }
        None if count == 0 => {
            transaction.execute(
                "DELETE FROM history_search_cursors WHERE session_id = ?1 AND stream = ?2",
                params![session, key.stream],
            )?;
        }
        None => {}
    }
    Ok(next >= count)
}

/// Whether the last item the cursor indexed is still where it was, so the
/// stream only grew since.
fn extends(
    connection: &Connection,
    key: &StreamKey,
    cursor: &Cursor,
) -> Result<bool, SessionError> {
    let Some(last_bytes) = cursor.last_bytes else {
        return Ok(false);
    };
    let Some(ordinal) = cursor.indexed.checked_sub(1) else {
        return Ok(true);
    };
    let row: Option<(i64, Vec<u8>)> = connection
        .prepare_cached(&format!(
            "SELECT byte_count, payload FROM {} AND ordinal = ?3",
            source(&key.stream)
        ))?
        .query_row(
            params![
                key.session.as_bytes().as_slice(),
                key.stream,
                to_i64(ordinal, ORDINAL_FIELD)?
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(damaged)?;
    let Some((bytes, stored)) = row else {
        return Ok(false);
    };
    if bytes != last_bytes {
        return Ok(false);
    }
    let Some(last_item) = &cursor.last_item else {
        return Ok(true);
    };
    Ok(stored_payload(&stored)
        .ok()
        .as_ref()
        .and_then(item_id)
        .is_some_and(|item| item.as_bytes().as_slice() == last_item))
}

fn index_item(
    transaction: &Transaction<'_>,
    key: &StreamKey,
    batch_start: usize,
    ordinal: usize,
    item: ItemId,
    payload: &Value,
    calls: &mut HashMap<String, String>,
) -> Result<(), SessionError> {
    let Some((kind, call_tool)) = classify(payload) else {
        return Ok(());
    };
    if let (Some(call), Some(tool)) = (call_id(payload), call_tool) {
        calls.insert(call.to_owned(), tool.to_owned());
    }
    let Some(body) = index_body(payload) else {
        return Ok(());
    };
    let tool = match kind {
        HistoryKind::ToolCall => call_tool.map(str::to_owned),
        HistoryKind::ToolResult => match call_id(payload) {
            Some(call) => match calls.get(call) {
                Some(tool) => Some(tool.clone()),
                None => called_tool(transaction, key, batch_start, ordinal, call)?,
            },
            None => None,
        },
        _ => None,
    };
    let at_ms = item.created_ms().unwrap_or_default();
    let inserted = transaction.execute(
        "INSERT INTO history_search_docs \
             (session_id, stream, ordinal, item_id, kind, tool, at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT DO NOTHING",
        params![
            key.session.as_bytes().as_slice(),
            key.stream,
            to_i64(ordinal, ORDINAL_FIELD)?,
            item.as_bytes().as_slice(),
            kind.code(),
            tool,
            to_i64(at_ms, ORDINAL_FIELD)?
        ],
    )?;
    if inserted == 1 {
        transaction.execute(
            "INSERT INTO history_search (rowid, body) VALUES (?1, ?2)",
            params![transaction.last_insert_rowid(), body],
        )?;
    }
    Ok(())
}

/// The tool a result answers, from a call indexed before this batch began.
fn called_tool(
    transaction: &Transaction<'_>,
    key: &StreamKey,
    batch_start: usize,
    ordinal: usize,
    call: &str,
) -> Result<Option<String>, SessionError> {
    let earliest = ordinal.saturating_sub(TOOL_CALL_LOOKBACK);
    if earliest >= batch_start {
        return Ok(None);
    }
    let mut statement = transaction.prepare(&format!(
        "SELECT payload FROM {} AND ordinal >= ?3 AND ordinal < ?4 ORDER BY ordinal DESC",
        source(&key.stream)
    ))?;
    let mut rows = statement.query(params![
        key.session.as_bytes().as_slice(),
        key.stream,
        to_i64(earliest, ORDINAL_FIELD)?,
        to_i64(batch_start, ORDINAL_FIELD)?
    ])?;
    while let Some(row) = rows.next().map_err(damaged)? {
        let stored: Vec<u8> = row.get(0)?;
        if let Ok(payload) = stored_payload(&stored)
            && let Some((HistoryKind::ToolCall, Some(tool))) = classify(&payload)
            && call_id(&payload) == Some(call)
        {
            return Ok(Some(tool.to_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::{self, File};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Sender};
    use std::thread;
    use std::time::{Duration, Instant};

    use rusqlite::config::DbConfig;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
    use rusqlite::params;
    use serde_json::Value;
    use test_case::test_case;

    use super::super::fixtures::{
        BASE_MS, CATCH_UP_BUDGET, PROJECT, SHELL, TestSession, assistant, catch_up, count,
        database, session_with, tool_call, tool_result, user, user_at,
    };
    use super::super::{
        CatchUp, HistoryKind, HistoryQuery, HistoryScope, HistoryStream, MERGE_ONCE, ProjectScope,
    };
    use super::{
        BATCH_ITEMS, BATCH_PAUSE, DELETE_COST, INDEX_VERSION_KEY, INDEXER_LOCK_FILE,
        OWNER_FILE_MODE, SESSION_NOTE, index_current,
    };
    use crate::id::{ItemId, SessionId};
    use crate::sessions::{SESSIONS_DB_FILE, SessionDatabase, compress_payload};
    use crate::{StateDir, try_exclusive_state_lock};

    const DOCS: &str = "SELECT count(*) FROM history_search_docs";
    const INDEXING_BUDGET: Duration = Duration::from_secs(5);
    const TERM_ROWS: &str =
        "SELECT count(*) FROM history_search WHERE history_search MATCH 'zebra'";
    const AGENT: &str = "toolu_agent";
    const STORED: &str = "stored before the call";
    const HOLD_WRITE_LOCK: &str = "BEGIN IMMEDIATE";
    const UNINDEXED_SESSIONS: usize = 3;
    const SMALL_SESSIONS: usize = 101;
    const MAX_SMALL_COMMITS: usize = SMALL_SESSIONS / 2;
    const LONG_STREAM: usize = BATCH_ITEMS + 1;
    const STALE_ROWS: &str =
        "SELECT count(*) FROM history_search WHERE history_search MATCH 'stale'";
    const INVALIDATED: &str =
        "SELECT count(*) FROM history_search_cursors WHERE last_bytes IS NULL";
    const INDEX_BYTES: &str = "SELECT sum(length(block)) FROM history_search_data";
    const SET_PAGE_BYTES: &str =
        "INSERT INTO history_search (history_search, rank) VALUES ('pgsz', ?1)";
    const DEFAULT_PAGE_BYTES: i64 = 4050;
    const SMALLEST_PAGE_BYTES: i64 = 32;
    const MERGE_ALL: &str = "INSERT INTO history_search (history_search) VALUES ('optimize')";
    /// FTS5 merges a level of the index once it has this many segments.
    const MERGED_SEGMENTS: usize = 4;
    const STRUCTURE: &str = "id = 10";
    const LAST_SEGMENT: &str = "id = (SELECT max(id) FROM history_search_data)";
    const MERGING_OFF: &str =
        "SELECT count(*) FROM history_search_config WHERE k = 'automerge' AND v = 0";
    /// Few enough that indexing them merges nothing, which would free pages.
    const WORDS: usize = 20;
    /// Enough for a deletion, too little for a merge.
    const SPARE_PAGES: i64 = 8;
    const MISPLACED_ITEM: &str = "UPDATE main_history_items SET ordinal = -2 \
         WHERE session_id = (SELECT session_id FROM subagent_streams)";
    const MISPLACED_SUBAGENT_ITEM: &str = "UPDATE subagent_history_items SET ordinal = -2";
    const ITEM_AT_THE_LAST_PLACE: &str =
        "UPDATE subagent_history_items SET ordinal = 9223372036854775807";
    /// A page of another kind of table.
    const DAMAGED_PAGE: &str = "PRAGMA writable_schema = ON; \
         UPDATE sqlite_schema SET rootpage = \
             (SELECT rootpage FROM sqlite_schema WHERE name = 'history_search_docs') \
         WHERE name = 'subagent_history_items'";
    const DAMAGED_CURSOR: &str = "INSERT INTO history_search_cursors \
             (session_id, stream, indexed, last_bytes) \
         SELECT session_id, subagent_id, -1, 1 FROM subagent_streams";
    /// A pass whose deadline has passed writes one batch. More passes than
    /// there are streams and notes.
    const PASSES: usize = 10;
    const SEVERAL_PAGES_OF_IDS: usize = 2_000;
    const LONGEST_ITEM: &str =
        "SELECT payload FROM main_history_items ORDER BY byte_count DESC LIMIT 1";
    /// A page that an item overflows into starts with the number of the next.
    const NEXT_PAGE_BYTES: usize = 4;
    const MIN_SQLITE: (u32, u32) = (3, 43);
    const SYNTHETIC_ITEMS: usize = 100_000;
    const SYNTHETIC_SESSIONS: usize = 100;
    const BENCHMARK_INDEX_BUDGET: Duration = Duration::from_secs(60);
    const VOCABULARY: usize = 20_000;
    const SYLLABLES: [&str; 16] = [
        "ka", "lo", "mi", "ren", "tu", "sa", "vel", "or", "qui", "dan", "pe", "zor", "il", "mu",
        "tex", "ba",
    ];
    const QUERIES: usize = 400;
    const SEED: u64 = 0x9e37_79b9_7f4a_7c15;
    const MEDIAN: f64 = 0.5;
    const PERCENTILE_95: f64 = 0.95;
    const SLOWEST: f64 = 1.0;
    const POOL: usize = 64;
    const POOL_PER_SESSION: usize = 8;
    const MIB: f64 = 1024.0 * 1024.0;
    const MILLIS_PER_SECOND: f64 = 1_000.0;

    thread_local! {
        pub(super) static WAITING_FOR_INDEXER: Cell<Option<Sender<()>>> = const { Cell::new(None) };
    }

    fn search(database: &SessionDatabase, text: &str) -> Vec<HistoryKind> {
        database
            .search_history(&HistoryQuery::new(text, HistoryScope::All))
            .unwrap()
            .hits
            .into_iter()
            .map(|hit| hit.kind)
            .collect()
    }

    #[test]
    fn bundled_sqlite_supports_contentless_delete() {
        let (_temp, database) = database();
        let version: String = database
            .connection()
            .query_row("SELECT sqlite_version()", [], |row| row.get(0))
            .unwrap();
        let mut parts = version.split('.').map(|part| part.parse::<u32>().unwrap());
        assert!((parts.next().unwrap(), parts.next().unwrap()) >= MIN_SQLITE);
    }

    #[test]
    fn appended_items_are_indexed_once() {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![user("zebra one"), assistant("two")]);
        let cursor = database.save(&session, None).unwrap();
        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 2);

        session.push_message(user("zebra three"));
        database.save(&session, Some(&cursor)).unwrap();

        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 1);
        assert_eq!(catch_up(&database, &HistoryScope::All), CatchUp::default());
        assert_eq!(count(&database, DOCS), 3);
        assert_eq!(count(&database, TERM_ROWS), 2);
    }

    #[test]
    fn a_rewritten_stream_is_indexed_again() {
        let (_temp, mut database) = database();
        let mut session = session_with(
            PROJECT,
            "t",
            vec![user("zebra"), assistant("old"), user("older")],
        );
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);

        session.replace_messages(vec![user("fresh"), assistant("answer")]);
        database.save(&session, None).unwrap();

        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 2);
        assert_eq!(count(&database, DOCS), 2);
        assert_eq!(count(&database, TERM_ROWS), 0);
        assert_eq!(search(&database, "fresh"), [HistoryKind::User]);
    }

    #[test]
    fn a_damaged_payload_does_not_block_older_sessions() {
        let (_temp, mut database) = database();
        let older = session_with(PROJECT, "old", vec![user("zebra")]);
        let mut newer = session_with(PROJECT, "new", vec![tool_call("c1", SHELL, "ls")]);
        newer.updated_at = older.updated_at + 1;
        let cursor = database.save(&newer, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        database
            .connection()
            .execute(
                "UPDATE main_history_items SET payload = zeroblob(length(payload))",
                [],
            )
            .unwrap();
        remove_notes(&database);
        database.save(&older, None).unwrap();

        assert_eq!(catch_up(&database, &HistoryScope::All).pending_sessions, 0);
        assert_eq!(count(&database, DOCS), 1);
        assert_eq!(search(&database, "zebra"), [HistoryKind::User]);

        newer.push_message(tool_result("c1", "answer"));
        database.save(&newer, Some(&cursor)).unwrap();
        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 1);
        assert_eq!(search(&database, "answer"), [HistoryKind::ToolResult]);
    }

    #[test]
    fn no_stream_scan_runs_under_the_write_lock() {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![]);
        session.set_subagent_messages(AGENT.into(), vec![user("zebra")]);
        database.save(&session, None).unwrap();
        let mut writing = false;
        database
            .connection_mut()
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                match ctx.action {
                    AuthAction::Transaction { operation } => {
                        writing = operation == TransactionOperation::Begin
                    }
                    AuthAction::Read {
                        table_name: "subagent_streams",
                        ..
                    } if writing => return Authorization::Deny,
                    _ => {}
                }
                Authorization::Allow
            }))
            .unwrap();
        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 1);
    }

    #[test]
    fn only_a_save_makes_the_index_look_at_the_session_again() {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![user("zebra")]);
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);

        let replacement = user("changed");
        let json = replacement.to_string();
        database
            .connection()
            .execute(
                "UPDATE main_history_items SET payload = ?1, byte_count = ?2",
                params![compress_payload(&json).unwrap(), json.len() as i64],
            )
            .unwrap();
        assert_eq!(catch_up(&database, &HistoryScope::All), CatchUp::default());
        assert_eq!(count(&database, TERM_ROWS), 1);
        session.replace_messages(vec![replacement]);
        database.save(&session, None).unwrap();
        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 1);
        assert_eq!(count(&database, TERM_ROWS), 0);
    }

    /// Runs `act` once, before the next transaction of `database` begins.
    fn at_next_begin(database: &mut SessionDatabase, act: impl FnOnce() + Send + 'static) {
        let mut act = Some(act);
        database
            .connection_mut()
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if let AuthAction::Transaction {
                    operation: TransactionOperation::Begin,
                } = ctx.action
                    && let Some(act) = act.take()
                {
                    act();
                }
                Authorization::Allow
            }))
            .unwrap();
    }

    #[test_case(false; "new_index")]
    #[test_case(true; "built_index")]
    fn a_save_after_the_scan_is_pending_for_the_next_pass(built: bool) {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![user("first")]);
        database.save(&session, None).unwrap();
        if built {
            catch_up(&database, &HistoryScope::All);
            session.push_message(user("second"));
            database.save(&session, None).unwrap();
        }
        let mut writer = SessionDatabase::open_state(database.state_dir()).unwrap();
        at_next_begin(&mut database, move || {
            session.set_subagent_messages(AGENT.into(), vec![assistant("zebra")]);
            writer.save(&session, None).unwrap();
        });
        assert_eq!(
            catch_up(&database, &HistoryScope::All),
            CatchUp {
                indexed_items: 1,
                pending_sessions: 1,
                behind: false
            }
        );
        assert_eq!(count(&database, TERM_ROWS), 0);
        assert_eq!(
            catch_up(&database, &HistoryScope::All),
            CatchUp {
                indexed_items: 1,
                pending_sessions: 0,
                behind: false
            }
        );
        assert_eq!(count(&database, TERM_ROWS), 1);
    }

    /// The messages a learner reads, sorted, when `act` runs between the check
    /// and the reading.
    fn learned(database: &SessionDatabase, act: impl FnOnce()) -> Option<Vec<String>> {
        let deadline = Instant::now() + CATCH_UP_BUDGET;
        let items = database
            .read_caught_up(&HistoryScope::All, deadline, |database| {
                act();
                database.history_timeline(
                    &HistoryScope::All,
                    &[HistoryKind::User],
                    BASE_MS,
                    BASE_MS + 1,
                    usize::MAX,
                )
            })
            .unwrap()?;
        let mut texts: Vec<_> = items.into_iter().map(|item| item.text).collect();
        texts.sort_unstable();
        Some(texts)
    }

    #[test_case(true; "rewritten")]
    #[test_case(false; "appended")]
    fn a_save_while_indexing_hides_no_older_message(rewritten: bool) {
        let (_temp, mut database) = database();
        let stored = user(STORED);
        let mut session = session_with(PROJECT, "t", vec![stored.clone()]);
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        database
            .save(&session_with(PROJECT, "other", vec![user("other")]), None)
            .unwrap();
        let mut writer = SessionDatabase::open_state(database.state_dir()).unwrap();
        let mut items = vec![stored, user_at(BASE_MS + 1, "new")];
        if rewritten {
            items.reverse();
        }
        at_next_begin(&mut database, move || {
            session.replace_messages(items);
            writer.save(&session, None).unwrap();
        });

        let all = Some(vec!["other".to_owned(), STORED.to_owned()]);
        let expected = if rewritten { None } else { all.clone() };
        assert_eq!(learned(&database, || ()), expected);
        assert_eq!(learned(&database, || ()), all);
    }

    #[test]
    fn a_save_after_the_check_hides_no_message() {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![user(STORED)]);
        database.save(&session, None).unwrap();
        let mut writer = SessionDatabase::open_state(database.state_dir()).unwrap();

        let texts = learned(&database, || {
            session.replace_messages(vec![user("fresh")]);
            writer.save(&session, None).unwrap();
        });

        assert_eq!(texts, Some(vec![STORED.to_owned()]));
    }

    #[test]
    fn a_rewrite_that_another_indexer_began_is_not_taken_for_growth() {
        let (_temp, mut database) = database();
        let stored = user(STORED);
        let mut session = session_with(PROJECT, "t", vec![stored.clone()]);
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        let mut writer = SessionDatabase::open_state(database.state_dir()).unwrap();
        at_next_begin(&mut database, move || {
            let mut items = long_stream();
            items.push(stored);
            session.replace_messages(items);
            writer.save(&session, None).unwrap();
            writer
                .catch_up_history_alone(&HistoryScope::All, Instant::now())
                .unwrap();
        });

        assert_eq!(learned(&database, || ()), None);
    }

    #[test]
    fn a_replacement_with_the_same_count_and_size_is_indexed() {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![user("zebra")]);
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        session.replace_messages(vec![user("fresh")]);
        database.save(&session, None).unwrap();
        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 1);
        assert_eq!(count(&database, TERM_ROWS), 0);
        assert_eq!(search(&database, "fresh"), [HistoryKind::User]);
    }

    fn count_commits(database: &mut SessionDatabase) -> Arc<AtomicUsize> {
        let commits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&commits);
        database
            .connection_mut()
            .commit_hook(Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }))
            .unwrap();
        commits
    }

    fn expired_batch(database: &mut SessionDatabase) -> CatchUp {
        let commits = count_commits(database);
        let progress = database
            .catch_up_history(&HistoryScope::All, Instant::now())
            .unwrap();
        assert_eq!(commits.load(Ordering::Relaxed), 1);
        progress
    }

    fn long_stream() -> Vec<Value> {
        (0..LONG_STREAM).map(|_| user("zebra")).collect()
    }

    #[test_case(false; "rewritten_main")]
    #[test_case(true; "removed_subagent")]
    fn clearing_a_stream_yields_to_other_writers(remove: bool) {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![]);
        if remove {
            session.set_subagent_messages(AGENT.into(), long_stream());
        } else {
            session.replace_messages(long_stream());
        }
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        if remove {
            session.prune_orphans(|_| Vec::new());
        } else {
            session.replace_messages(vec![user("fresh")]);
        }
        database.save(&session, None).unwrap();

        let progress = expired_batch(&mut database);
        let removed = LONG_STREAM - count(&database, DOCS) as usize;
        assert!((1..=BATCH_ITEMS / DELETE_COST).contains(&removed));
        assert_eq!(
            progress,
            CatchUp {
                indexed_items: 0,
                pending_sessions: 1,
                behind: true
            }
        );
        assert!(search(&database, "zebra").is_empty());
        let writer = SessionDatabase::open_state(database.state_dir()).unwrap();
        writer.connection().busy_timeout(Duration::ZERO).unwrap();
        writer.mark_opened(session.id).unwrap();

        let expected = usize::from(!remove);
        assert_eq!(
            catch_up(&database, &HistoryScope::All).indexed_items,
            expected
        );
        assert_eq!(count(&database, TERM_ROWS), 0);
        assert_eq!(search(&database, "fresh").len(), expected);
    }

    #[test]
    fn restoring_a_partly_cleared_stream_leaves_no_hole() {
        let (_temp, mut database) = database();
        let original = long_stream();
        let mut session = session_with(PROJECT, "t", original.clone());
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        session.replace_messages(vec![user("fresh")]);
        database.save(&session, None).unwrap();
        assert_eq!(expired_batch(&mut database).indexed_items, 0);

        session.replace_messages(original);
        database.save(&session, None).unwrap();
        assert_eq!(
            catch_up(&database, &HistoryScope::All).indexed_items,
            LONG_STREAM
        );
        assert_eq!(count(&database, TERM_ROWS) as usize, LONG_STREAM);
        assert!(search(&database, "fresh").is_empty());
    }

    fn change_index_version(database: &SessionDatabase) {
        database
            .connection()
            .execute(
                "UPDATE state SET value = '0' WHERE key = ?1",
                [INDEX_VERSION_KEY],
            )
            .unwrap();
    }

    fn index_many_streams(database: &mut SessionDatabase) -> usize {
        let mut session = session_with(PROJECT, "t", long_stream());
        for i in 0..LONG_STREAM {
            session.set_subagent_messages(i.to_string(), vec![assistant("zebra")]);
        }
        database.save(&session, None).unwrap();
        catch_up(database, &HistoryScope::All).indexed_items
    }

    #[test]
    fn a_rebuild_pauses_between_write_transactions() {
        let (_temp, mut database) = database();
        let total = index_many_streams(&mut database);
        change_index_version(&database);
        let (begin, starts) = mpsc::channel();
        let (commit, ends) = mpsc::channel();
        let connection = database.connection_mut();
        connection
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if let AuthAction::Transaction {
                    operation: TransactionOperation::Begin,
                } = ctx.action
                {
                    begin.send(Instant::now()).unwrap();
                }
                Authorization::Allow
            }))
            .unwrap();
        connection
            .commit_hook(Some(move || {
                commit.send(Instant::now()).unwrap();
                false
            }))
            .unwrap();

        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, total);
        let mut starts = starts.try_iter().collect::<Vec<_>>();
        let ends = ends.try_iter().collect::<Vec<_>>();
        let _only_reads = starts.pop();
        assert_eq!(starts.len(), ends.len());
        assert!(starts.len() > 1);
        for (start, end) in starts[1..].iter().zip(ends) {
            assert!(start.duration_since(end) >= BATCH_PAUSE);
        }
    }

    #[test]
    fn a_version_change_resumes_in_bounded_batches() {
        let (_temp, mut database) = database();
        let total = index_many_streams(&mut database);
        database
            .connection()
            .execute_batch(
                "DELETE FROM history_search; \
                 INSERT INTO history_search(rowid, body) SELECT doc, 'stale' FROM history_search_docs;",
            )
            .unwrap();
        change_index_version(&database);

        let cursors = count(&database, "SELECT count(*) FROM history_search_cursors") as usize;
        let mut invalidated = 0;
        while invalidated < cursors {
            let progress = expired_batch(&mut database);
            assert!(!index_current(database.connection()).unwrap());
            assert_eq!(
                progress,
                CatchUp {
                    indexed_items: 0,
                    pending_sessions: 1,
                    behind: true
                }
            );
            let now = count(&database, INVALIDATED) as usize;
            assert!((1..=BATCH_ITEMS).contains(&(now - invalidated)));
            invalidated = now;
            assert_eq!(count(&database, STALE_ROWS) as usize, total);
        }
        assert!(invalidated > BATCH_ITEMS);
        let mut indexed = 0;
        let mut stale = total;
        loop {
            let progress = expired_batch(&mut database);
            assert!(index_current(database.connection()).unwrap());
            let remaining = count(&database, STALE_ROWS) as usize;
            let cleared = stale - remaining;
            assert!(cleared <= BATCH_ITEMS / DELETE_COST);
            assert!(progress.indexed_items <= BATCH_ITEMS - cleared * DELETE_COST);
            assert!(cleared + progress.indexed_items > 0);
            stale = remaining;
            indexed += progress.indexed_items;
            if progress.pending_sessions == 0 {
                break;
            }
        }
        assert_eq!(stale, 0);
        assert_eq!(indexed, total);
        assert_eq!(count(&database, DOCS) as usize, total);
        assert_eq!(count(&database, TERM_ROWS) as usize, total);
        assert_eq!(catch_up(&database, &HistoryScope::All), CatchUp::default());
    }

    fn remove_notes(database: &SessionDatabase) {
        database
            .connection()
            .execute(
                "DELETE FROM history_search_cursors WHERE stream = ?1",
                [SESSION_NOTE],
            )
            .unwrap();
    }

    #[test_case(false; "new_index")]
    #[test_case(true; "without_session_notes")]
    fn small_sessions_share_write_transactions(built: bool) {
        let (_temp, mut database) = database();
        for _ in 0..SMALL_SESSIONS {
            database
                .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
                .unwrap();
        }
        if built {
            catch_up(&database, &HistoryScope::All);
            remove_notes(&database);
        }
        let commits = count_commits(&mut database);
        let progress = catch_up(&database, &HistoryScope::All);
        assert_eq!(progress.pending_sessions, 0);
        assert_eq!(
            progress.indexed_items,
            if built { 0 } else { SMALL_SESSIONS }
        );
        let writes = commits.load(Ordering::Relaxed);
        assert!(
            (1..=MAX_SMALL_COMMITS).contains(&writes),
            "{writes} commits"
        );
    }

    #[test]
    fn an_existing_index_without_session_notes_is_scanned_once() {
        let (_temp, mut database) = database();
        database
            .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
            .unwrap();
        catch_up(&database, &HistoryScope::All);
        remove_notes(&database);
        assert_eq!(catch_up(&database, &HistoryScope::All), CatchUp::default());
        database
            .connection_mut()
            .authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
                AuthAction::Read {
                    table_name: "main_history_items" | "subagent_streams" | "subagent_history_items",
                    ..
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }))
            .unwrap();
        assert_eq!(catch_up(&database, &HistoryScope::All), CatchUp::default());
    }

    #[test]
    fn subagent_streams_are_indexed_apart() {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![user("parent")]);
        session.set_subagent_messages(AGENT.to_owned(), vec![assistant("zebra child")]);
        database.save(&session, None).unwrap();

        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 2);

        let page = database
            .search_history(&HistoryQuery::new(
                "zebra",
                HistoryScope::Session(session.id),
            ))
            .unwrap();
        assert_eq!(
            page.hits[0].reference.stream,
            HistoryStream::Subagent(AGENT.to_owned())
        );
    }

    #[test]
    fn forgetting_a_session_clears_its_index() {
        let (_temp, mut database) = database();
        let session = session_with(PROJECT, "t", vec![user("zebra")]);
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        assert_eq!(count(&database, TERM_ROWS), 1);

        database.delete(session.id, None).unwrap();

        assert_eq!(count(&database, DOCS), 0);
        assert_eq!(count(&database, TERM_ROWS), 0);
        assert_eq!(
            count(&database, "SELECT count(*) FROM history_search_cursors"),
            0
        );
    }

    #[test_case(DEFAULT_PAGE_BYTES, false; "all_of_a_small_index")]
    #[test_case(SMALLEST_PAGE_BYTES, true; "part_of_an_index_with_many_pages")]
    fn a_deletion_merges_once_and_later_batches_merge_again(page_bytes: i64, more_to_merge: bool) {
        let (_temp, mut database) = database();
        database
            .connection()
            .execute(SET_PAGE_BYTES, [page_bytes])
            .unwrap();
        let [deleted, mut kept] = ["deleted", "kept"].map(|name| {
            let items = (0..LONG_STREAM).map(|item| user(&format!("zebra {name}{item}")));
            session_with(PROJECT, name, items.collect())
        });
        database.save(&deleted, None).unwrap();
        database.save(&kept, None).unwrap();
        catch_up(&database, &HistoryScope::All);

        database.delete(deleted.id, None).unwrap();
        assert_eq!(count(&database, TERM_ROWS) as usize, LONG_STREAM);
        let left = count(&database, INDEX_BYTES);
        database.connection().execute(MERGE_ALL, []).unwrap();
        let merged = count(&database, INDEX_BYTES);
        assert_eq!(merged < left, more_to_merge);

        kept.replace_messages(vec![user("fresh")]);
        database.save(&kept, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        assert!(count(&database, INDEX_BYTES) < merged);
    }

    /// Another connection to `database`, which `damage` changed underneath.
    fn reopened_after(database: &SessionDatabase, damage: &str) -> SessionDatabase {
        let connection = database.connection();
        connection
            .set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, false)
            .unwrap();
        connection.execute_batch(damage).unwrap();
        SessionDatabase::open_state(database.state_dir()).unwrap()
    }

    #[test_case(MISPLACED_ITEM, 2; "an_item_before_the_first_place")]
    #[test_case(MISPLACED_SUBAGENT_ITEM, 2; "a_subagent_item_before_the_first_place")]
    #[test_case(ITEM_AT_THE_LAST_PLACE, 2; "an_item_at_the_last_place")]
    #[test_case(DAMAGED_PAGE, 2; "a_damaged_page")]
    #[test_case(DAMAGED_CURSOR, 3; "a_damaged_cursor")]
    fn damage_keeps_nothing_else_from_the_index(damage: &str, readable: usize) {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![user("zebra")]);
        session.set_subagent_messages(AGENT.into(), vec![assistant("zebra")]);
        for session in [session, session_with(PROJECT, "other", vec![user("zebra")])] {
            database.save(&session, None).unwrap();
        }

        let reopened = reopened_after(&database, damage);
        let passes = (0..PASSES).map(|_| {
            reopened
                .catch_up_history(&HistoryScope::All, Instant::now())
                .unwrap()
        });

        assert_eq!(
            passes.map(|pass| pass.indexed_items).sum::<usize>(),
            readable
        );
        assert_eq!(catch_up(&reopened, &HistoryScope::All), CatchUp::default());
        assert_eq!(count(&reopened, TERM_ROWS) as usize, readable);
    }

    #[test_case(false => vec![STORED]; "before_it_is_indexed")]
    #[test_case(true => vec![STORED, "zebra", "zebra", "zebra"]; "after_it_was_indexed")]
    fn a_page_that_cannot_be_read_hides_no_other_session(indexed: bool) -> Vec<String> {
        let (_temp, mut database) = database();
        let ids = (0..SEVERAL_PAGES_OF_IDS).map(|_| ItemId::generate().to_string());
        let mut items = [(); 4].map(|()| user("zebra")).to_vec();
        // To look up the item behind this one, SQLite also reads this one.
        items.insert(2, user(&ids.collect::<String>()));
        for items in [vec![user(STORED)], items] {
            database
                .save(&session_with(PROJECT, "t", items), None)
                .unwrap();
        }
        if indexed {
            catch_up(&database, &HistoryScope::All);
        }
        let stored: Vec<u8> = database
            .connection()
            .query_row(LONGEST_ITEM, [], |row| row.get(0))
            .unwrap();
        let page_bytes = count(&database, "PRAGMA page_size") as usize;
        let state = database.state_dir().clone();
        // The last connection to close moves everything into the file.
        drop(database);
        let path = state.path().join(SESSIONS_DB_FILE);
        let mut file = fs::read(&path).unwrap();
        file.chunks_mut(page_bytes)
            .find(|page| {
                let held = &page[NEXT_PAGE_BYTES..];
                stored.windows(held.len()).any(|bytes| bytes == held)
            })
            .unwrap()
            .fill(0);
        fs::write(&path, file).unwrap();

        let damaged = SessionDatabase::open_state(&state).unwrap();
        let texts = learned(&damaged, || ()).unwrap();
        let query = HistoryQuery::new("zebra", HistoryScope::All);
        for hit in damaged.search_history(&query).unwrap().hits {
            if !hit.snippet.text.is_empty() {
                damaged.read_history(&hit.reference, 0, 1, 1).unwrap();
            }
        }
        texts
    }

    fn delete_with_failing_merge(database: &mut SessionDatabase, session: SessionId) {
        assert!(database.connection().execute(MERGE_ONCE, []).is_err());
        database.delete(session, None).unwrap();
        assert!(database.tombstone_version(session).unwrap().is_some());
        assert_eq!(count(database, MERGING_OFF), 0);
    }

    #[test_case(LAST_SEGMENT, true; "a_segment")]
    #[test_case(LAST_SEGMENT, false; "a_segment_when_the_session_is_not_indexed")]
    #[test_case(STRUCTURE, false; "the_structure_when_the_session_is_not_indexed")]
    fn a_damaged_index_does_not_stop_a_deletion(damaged: &str, indexed: bool) {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![]);
        for _ in 0..MERGED_SEGMENTS {
            session = session_with(PROJECT, "t", vec![user("zebra")]);
            database.save(&session, None).unwrap();
            catch_up(&database, &HistoryScope::All);
        }
        if !indexed {
            session = session_with(PROJECT, "t", vec![user("zebra")]);
            database.save(&session, None).unwrap();
        }
        let sql = format!("DELETE FROM history_search_data WHERE {damaged}");
        delete_with_failing_merge(&mut reopened_after(&database, &sql), session.id);
    }

    #[test]
    fn a_full_disk_while_merging_does_not_stop_a_deletion() {
        let (_temp, mut database) = database();
        for session in 0..MERGED_SEGMENTS {
            let items = (0..LONG_STREAM).map(|item| {
                let words = (0..WORDS).map(|word| format!("s{session}i{item}w{word} "));
                user(&words.collect::<String>())
            });
            database
                .save(&session_with(PROJECT, "t", items.collect()), None)
                .unwrap();
            catch_up(&database, &HistoryScope::All);
        }
        let short = session_with(PROJECT, "t", vec![user("zebra")]);
        database.save(&short, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        let pages = count(&database, "PRAGMA page_count") + SPARE_PAGES;
        database
            .connection()
            .pragma_update(None, "max_page_count", pages)
            .unwrap();

        delete_with_failing_merge(&mut database, short.id);
    }

    #[test]
    fn a_new_index_version_rebuilds_everything() {
        let (_temp, mut database) = database();
        let session = session_with(PROJECT, "t", vec![user("zebra"), assistant("two")]);
        database.save(&session, None).unwrap();
        catch_up(&database, &HistoryScope::All);
        change_index_version(&database);

        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 2);
        assert_eq!(count(&database, TERM_ROWS), 1);
    }

    /// Another writer holding the lock leaves what changed pending, and the search answers from
    /// what is indexed instead of failing.
    #[test]
    fn a_held_write_lock_leaves_the_catch_up_pending() {
        let (temp, mut database) = database();
        database
            .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
            .unwrap();
        catch_up(&database, &HistoryScope::All);
        database
            .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
            .unwrap();
        let writer =
            SessionDatabase::open_state(&StateDir::from_path(temp.path().to_path_buf())).unwrap();
        writer.connection().execute_batch(HOLD_WRITE_LOCK).unwrap();

        let progress = database
            .catch_up_history(&HistoryScope::All, Instant::now())
            .unwrap();

        assert_eq!(
            progress,
            CatchUp {
                indexed_items: 0,
                pending_sessions: 1,
                behind: true
            }
        );
        assert_eq!(search(&database, "zebra"), [HistoryKind::User]);
    }

    #[test_case(false; "new_index")]
    #[test_case(true; "built_index")]
    fn a_passed_deadline_still_indexes_a_first_batch(built: bool) {
        let (_temp, mut database) = database();
        if built {
            database
                .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
                .unwrap();
            catch_up(&database, &HistoryScope::All);
        }
        for _ in 0..UNINDEXED_SESSIONS {
            database
                .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
                .unwrap();
        }

        let progress = database
            .catch_up_history(&HistoryScope::All, Instant::now())
            .unwrap();

        assert!(progress.indexed_items > 0);
        assert_eq!(
            progress.indexed_items + progress.pending_sessions,
            UNINDEXED_SESSIONS
        );
        assert!(index_current(database.connection()).unwrap());
        let left = catch_up(&database, &HistoryScope::All);
        assert_eq!(left.indexed_items, progress.pending_sessions);
    }

    fn hold_indexer_lock(database: &SessionDatabase) -> File {
        let lock = database.state_dir().path().join(INDEXER_LOCK_FILE);
        try_exclusive_state_lock(&lock, OWNER_FILE_MODE)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_busy_indexer_keeps_an_expired_search_read_only() {
        let (_temp, mut database) = database();
        let session = session_with(PROJECT, "t", vec![user("zebra")]);
        database.save(&session, None).unwrap();
        database
            .save(&session_with(PROJECT, "other", vec![user("other")]), None)
            .unwrap();
        let _indexing = hold_indexer_lock(&database);
        let commits = count_commits(&mut database);

        let progress = database
            .catch_up_history(&HistoryScope::Session(session.id), Instant::now())
            .unwrap();

        assert_eq!(commits.load(Ordering::Relaxed), 0);
        assert_eq!(
            progress,
            CatchUp {
                indexed_items: 0,
                pending_sessions: 1,
                behind: true
            }
        );
    }

    #[test]
    fn a_search_waits_for_the_indexer_to_let_go() {
        let (_temp, mut database) = database();
        database
            .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
            .unwrap();
        let indexing = hold_indexer_lock(&database);
        let (waiting, started) = mpsc::channel();
        let search = thread::spawn(move || {
            WAITING_FOR_INDEXER.set(Some(waiting));
            catch_up(&database, &HistoryScope::All)
        });

        let blocked = started.recv_timeout(INDEXING_BUDGET);
        drop(indexing);
        let progress = search.join().unwrap();
        blocked.unwrap();
        assert_eq!(
            progress,
            CatchUp {
                indexed_items: 1,
                pending_sessions: 0,
                behind: false
            }
        );
    }

    #[test]
    fn a_second_indexer_leaves_the_work_to_the_first() {
        let (_temp, mut database) = database();
        database
            .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
            .unwrap();
        let indexing = hold_indexer_lock(&database);
        let deadline = Instant::now() + INDEXING_BUDGET;

        let waiting = database
            .catch_up_history_alone(&HistoryScope::All, deadline)
            .unwrap();
        drop(indexing);
        let alone = database
            .catch_up_history_alone(&HistoryScope::All, deadline)
            .unwrap();

        assert!(waiting.is_none());
        assert!(alone.is_some_and(|progress| progress.indexed_items > 0));
    }

    #[test_case(true; "same_batch")]
    #[test_case(false; "earlier_batch")]
    fn a_tool_result_carries_its_calls_tool(same_batch: bool) {
        let (_temp, mut database) = database();
        let mut session = session_with(PROJECT, "t", vec![tool_call("c1", SHELL, "ls")]);
        let cursor = database.save(&session, None).unwrap();
        if !same_batch {
            catch_up(&database, &HistoryScope::All);
        }
        session.push_message(tool_result("c1", "zebra.txt"));
        database.save(&session, Some(&cursor)).unwrap();
        catch_up(&database, &HistoryScope::All);

        let mut query = HistoryQuery::new("zebra", HistoryScope::All);
        query.tools = Some(vec![SHELL.to_owned()]);
        let page = database.search_history(&query).unwrap();

        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].kind, HistoryKind::ToolResult);
        assert_eq!(page.hits[0].tool.as_deref(), Some(SHELL));
    }

    #[test]
    fn scope_limits_what_is_indexed() {
        let (_temp, mut database) = database();
        database
            .save(&session_with(PROJECT, "t", vec![user("zebra")]), None)
            .unwrap();
        database
            .save(&session_with("/elsewhere", "t", vec![user("zebra")]), None)
            .unwrap();

        let scope = HistoryScope::Project(ProjectScope::Local(vec![PROJECT.into()]));
        assert_eq!(catch_up(&database, &scope).indexed_items, 1);
        assert_eq!(catch_up(&database, &HistoryScope::All).indexed_items, 1);
    }

    fn index_corpus(database: &SessionDatabase) -> CatchUp {
        let pauses = SYNTHETIC_ITEMS.div_ceil(BATCH_ITEMS) - 1;
        let budget = BENCHMARK_INDEX_BUDGET + BATCH_PAUSE * pauses as u32;
        database
            .catch_up_history(&HistoryScope::All, Instant::now() + budget)
            .unwrap()
    }

    /// Run with `--ignored --nocapture` to measure catch-up throughput.
    #[test]
    #[ignore = "benchmark"]
    fn catch_up_throughput() {
        let (_temp, mut database) = database();
        let per_session = SYNTHETIC_ITEMS / SYNTHETIC_SESSIONS;
        for session_index in 0..SYNTHETIC_SESSIONS {
            let items = (0..per_session)
                .map(|index| match index % 3 {
                    0 => user(&format!(
                        "session {session_index} asks about retry loop {index}"
                    )),
                    1 => tool_call(&format!("c{index}"), SHELL, "cargo nextest run -p caudra"),
                    _ => tool_result(&format!("c{}", index - 1), &"test result ok\n".repeat(40)),
                })
                .collect();
            let session: TestSession = session_with(PROJECT, "bench", items);
            database.save(&session, None).unwrap();
        }
        let started = Instant::now();
        let progress = index_corpus(&database);
        let elapsed = started.elapsed();
        println!(
            "indexed {} items in {elapsed:?} ({:.0} items/s)",
            progress.indexed_items,
            progress.indexed_items as f64 / elapsed.as_secs_f64()
        );
        assert_eq!(progress.indexed_items, SYNTHETIC_ITEMS);
    }

    /// A deterministic generator, so every run measures the same corpus.
    struct Corpus(u64);

    impl Corpus {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }

        /// A word's rank, log-uniform over the vocabulary, which gives the long tail of
        /// conversational text: a few words everywhere and most of them rare.
        fn rank(&mut self) -> usize {
            let uniform = self.next() as f64 / u64::MAX as f64;
            ((VOCABULARY as f64).powf(uniform) as usize).clamp(1, VOCABULARY) - 1
        }

        /// `least` words and up to `spread` more.
        fn text(&mut self, vocabulary: &[String], least: usize, spread: usize) -> String {
            let words = least + self.below(spread);
            (0..words)
                .map(|_| vocabulary[self.rank()].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        }
    }

    fn vocabulary() -> Vec<String> {
        (0..VOCABULARY)
            .map(|rank| {
                let mut word = String::new();
                let mut rest = rank + SYLLABLES.len();
                while rest > 0 {
                    word.push_str(SYLLABLES[rest % SYLLABLES.len()]);
                    rest /= SYLLABLES.len();
                }
                word
            })
            .collect()
    }

    fn pages(database: &SessionDatabase) -> u64 {
        let pragma = |name: &str| -> u64 {
            database
                .connection()
                .query_row(&format!("PRAGMA {name}"), [], |row| row.get::<_, i64>(0))
                .unwrap()
                .unsigned_abs()
        };
        (pragma("page_count") - pragma("freelist_count")) * pragma("page_size")
    }

    /// Run with `--ignored --nocapture`: index size against the text it covers, and lexical
    /// query latency over a varied 100k-item corpus, as the funnel asks for its pool.
    #[test]
    #[ignore = "benchmark"]
    fn query_latency_and_index_size() {
        let (_temp, mut database) = database();
        let vocabulary = vocabulary();
        let mut corpus = Corpus(SEED);
        let per_session = SYNTHETIC_ITEMS / SYNTHETIC_SESSIONS;
        let mut text_bytes = 0;
        for session_index in 0..SYNTHETIC_SESSIONS {
            let items = (0..per_session)
                .map(|index| {
                    let item = match index % 4 {
                        0 => user(&corpus.text(&vocabulary, 10, 30)),
                        1 => assistant(&corpus.text(&vocabulary, 30, 120)),
                        2 => {
                            tool_call(&format!("c{index}"), SHELL, &corpus.text(&vocabulary, 3, 8))
                        }
                        _ => tool_result(
                            &format!("c{}", index - 1),
                            &corpus.text(&vocabulary, 50, 350),
                        ),
                    };
                    text_bytes += item.to_string().len();
                    item
                })
                .collect();
            let session: TestSession =
                session_with(PROJECT, &format!("bench {session_index}"), items);
            database.save(&session, None).unwrap();
        }
        let before = pages(&database);
        let started = Instant::now();
        assert_eq!(index_corpus(&database).indexed_items, SYNTHETIC_ITEMS);
        let indexed_in = started.elapsed();
        let index_bytes = pages(&database) - before;

        let mut latencies: Vec<f64> = (0..QUERIES)
            .map(|index| {
                let words = 1 + index % 3;
                let text = (0..words)
                    .map(|_| vocabulary[corpus.rank()].as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let query = HistoryQuery {
                    limit: POOL,
                    per_session_cap: Some(POOL_PER_SESSION),
                    ..HistoryQuery::new(text, HistoryScope::All)
                };
                let started = Instant::now();
                database.search_history(&query).unwrap();
                started.elapsed().as_secs_f64() * MILLIS_PER_SECOND
            })
            .collect();
        latencies.sort_by(f64::total_cmp);
        let at = |share: f64| latencies[((latencies.len() - 1) as f64 * share) as usize];
        println!(
            "corpus: {SYNTHETIC_ITEMS} items, {:.1} MiB of item JSON; indexed in {indexed_in:?}",
            text_bytes as f64 / MIB
        );
        println!(
            "index: {:.1} MiB, {:.2}x the item JSON",
            index_bytes as f64 / MIB,
            index_bytes as f64 / text_bytes as f64
        );
        println!(
            "query ({QUERIES} queries, pool {POOL}, {POOL_PER_SESSION} per session): p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms",
            at(MEDIAN),
            at(PERCENTILE_95),
            at(SLOWEST)
        );
    }
}
