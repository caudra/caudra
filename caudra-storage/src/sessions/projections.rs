//! What each subagent stream's items say of the calls in them, kept beside
//! the stream so a load reads it without decoding the stream's payloads.
//! Payloads stay authoritative. Every save writes the facts of what it writes;
//! streams written before the facts existed hold none until [`backfill_step`]
//! fills them in, and until then readers decode the payloads as before.

use std::collections::HashMap;
use std::time::Duration;

use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{
    SessionError, WriteTiming, decompress_payload, from_i64_usize, query_stream_histories, to_i64,
};
use crate::StorageError;
use crate::id::SessionId;

/// Schema 89: nullable facts beside the stream they derive from.
pub(super) const COLUMNS: &str = "
ALTER TABLE subagent_streams ADD COLUMN projection TEXT;
";

/// The first element of a stored stream projection, the JSON triple of this
/// format, the stream's [`StreamFacts`], and how many of its first items they
/// cover. A reader takes a projection in any other format for none.
const PROJECTION_FORMAT: u8 = 1;
const BACKFILL_OPERATION: &str = "session facts backfill";
const STREAM_PAYLOAD_FIELD: &str = "subagent history payload";
const PROJECTION_FIELD: &str = "subagent_streams.projection";
const STREAM_BYTES_FIELD: &str = "subagent_history_items.byte_count";
const BUSY_TIMEOUT_NOT_RESTORED: &str = "could not restore the busy timeout after a backfill";
/// The most stream projections one backfill transaction writes.
const BACKFILL_STREAMS: usize = 16;
const BACKFILL_LIMITS: BackfillLimits = BackfillLimits {
    step: 2 * 1024 * 1024,
    stream: 32 * 1024 * 1024,
};
const DISCARDED_STEP: BackfillStep = BackfillStep {
    streams: 0,
    discarded: true,
};

/// Each stream's encoded projection, `None` for one left to the payload path.
type EncodedStreams = Vec<(String, Option<String>)>;

/// What a subagent stream's items say of the calls in them, in item order:
/// each call's id and tool name, the calls its results answer, and the ids
/// its compactions retained. Stored beside the stream as its projection, in
/// [`PROJECTION_FORMAT`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamFacts {
    pub calls: Vec<(String, Option<String>)>,
    pub results: Vec<String>,
    pub retained: Vec<String>,
}

impl StreamFacts {
    /// The ids of the calls and results the stream holds.
    pub fn call_ids(&self) -> impl Iterator<Item = &String> {
        self.calls.iter().map(|(id, _)| id).chain(&self.results)
    }

    fn push(&mut self, item: FactItem) {
        match item.kind {
            FactKind::ToolCall => {
                if let Some(call_id) = item.call_id {
                    self.calls.push((call_id, item.name));
                }
            }
            FactKind::ToolResult => self.results.extend(item.call_id),
            FactKind::AssistantText => self.retained.extend(item.retained_subagent_ids),
            FactKind::Other => {}
        }
    }

    fn extend(&mut self, later: &Self) {
        self.calls.extend_from_slice(&later.calls);
        self.results.extend_from_slice(&later.results);
        self.retained.extend_from_slice(&later.retained);
    }
}

impl FromIterator<FactItem> for StreamFacts {
    fn from_iter<I: IntoIterator<Item = FactItem>>(items: I) -> Self {
        let mut facts = Self::default();
        for item in items {
            facts.push(item);
        }
        facts
    }
}

/// The part of a stored history item [`StreamFacts`] reads.
#[derive(Deserialize)]
struct FactItem {
    #[serde(rename = "type")]
    kind: FactKind,
    call_id: Option<String>,
    name: Option<String>,
    #[serde(default)]
    retained_subagent_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FactKind {
    ToolCall,
    ToolResult,
    AssistantText,
    #[serde(other)]
    Other,
}

/// Adds the facts of the stream item serialized as `payload` to `facts`,
/// which become `None` once an item is not a history item.
pub(super) fn add_facts(facts: &mut Option<StreamFacts>, payload: &str) {
    if let Some(stream) = facts {
        match serde_json::from_str(payload) {
            Ok(item) => stream.push(item),
            Err(_) => *facts = None,
        }
    }
}

/// Stores the facts of stream `stream` once a save wrote the items `added`
/// describes from ordinal `start` on, `total` items in all. Facts for the
/// items before `start` come from the stored ones, and the stream's facts are
/// cleared when those do not cover exactly them or `added` is `None`.
pub(super) fn write_stream_facts(
    connection: &Connection,
    session_id: SessionId,
    stream: &str,
    start: usize,
    added: Option<&StreamFacts>,
    total: usize,
) -> Result<(), SessionError> {
    let projection = match added {
        Some(added) if start == 0 => Some(encode_projection(added, total)?),
        Some(added) => stored_facts(connection, session_id, stream)?
            .filter(|(_, count)| *count == start)
            .map(|(mut facts, _)| {
                facts.extend(added);
                encode_projection(&facts, total)
            })
            .transpose()?,
        None => None,
    };
    connection
        .prepare_cached(
            "UPDATE subagent_streams SET projection = ?3 \
             WHERE session_id = ?1 AND subagent_id = ?2",
        )?
        .execute(params![
            session_id.as_bytes().as_slice(),
            stream,
            projection
        ])?;
    Ok(())
}

fn encode_projection(facts: &StreamFacts, count: usize) -> Result<String, SessionError> {
    Ok(serde_json::to_string(&(PROJECTION_FORMAT, facts, count)).map_err(StorageError::from)?)
}

/// The facts `projection` holds and how many items they cover, `None` when
/// it holds none in this format.
fn decode_projection(projection: &str) -> Option<(StreamFacts, usize)> {
    let (format, facts, count): (u8, StreamFacts, usize) = serde_json::from_str(projection).ok()?;
    (format == PROJECTION_FORMAT).then_some((facts, count))
}

/// The facts stored for `stream` and how many items they cover.
fn stored_facts(
    connection: &Connection,
    session_id: SessionId,
    stream: &str,
) -> Result<Option<(StreamFacts, usize)>, SessionError> {
    let projection: Option<String> = connection
        .prepare_cached(
            "SELECT projection FROM subagent_streams WHERE session_id = ?1 AND subagent_id = ?2",
        )?
        .query_row(params![session_id.as_bytes().as_slice(), stream], |row| {
            row.get(0)
        })
        .optional()?
        .flatten();
    Ok(projection.as_deref().and_then(decode_projection))
}

/// The stored facts of each stream `lengths` names that cover exactly the
/// items it counts.
pub(super) fn query_stream_facts(
    connection: &Connection,
    session_id: SessionId,
    lengths: &HashMap<String, usize>,
) -> Result<HashMap<String, StreamFacts>, SessionError> {
    let mut statement = connection.prepare_cached(
        "SELECT subagent_id, projection FROM subagent_streams \
         WHERE session_id = ?1 AND projection IS NOT NULL",
    )?;
    let mut rows = statement.query(params![session_id.as_bytes().as_slice()])?;
    let mut facts = HashMap::new();
    while let Some(row) = rows.next()? {
        let stream: String = row.get(0)?;
        let Some(&length) = lengths.get(&stream) else {
            continue;
        };
        if let Some((stream_facts, count)) = decode_projection(&row.get::<_, String>(1)?)
            && count == length
        {
            facts.insert(stream, stream_facts);
        }
    }
    Ok(facts)
}

/// The facts of `streams` decoded from their items, with how many items each holds.
pub(super) fn decode_stream_facts(
    connection: &Connection,
    session_id: SessionId,
    streams: &[String],
) -> Result<Vec<(String, usize, StreamFacts)>, SessionError> {
    Ok(
        query_stream_histories::<FactItem>(connection, session_id, streams)?
            .into_iter()
            .map(|(stream, items)| (stream, items.len(), items.into_iter().collect()))
            .collect(),
    )
}

/// How far filling in one session's missing stream facts got. Each step reads
/// one bounded batch outside any write lock, then writes it in a short
/// transaction unless the session was written since the read. Streams holding
/// an item that is no history item are passed over.
#[derive(Debug)]
pub struct ProjectionBackfill {
    session_id: SessionId,
    after_stream: Option<String>,
    finished: bool,
}

/// What one backfill step filled in.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BackfillStep {
    pub streams: usize,
    /// The step wrote nothing: its read went stale, or another connection
    /// held the write lock.
    pub discarded: bool,
}

impl ProjectionBackfill {
    pub fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            after_stream: None,
            finished: false,
        }
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

/// The payload bytes a backfill reads, uncompressed as `byte_count` counts
/// them, so a row is weighed before it is read.
struct BackfillLimits {
    /// What one batch reads, unless its first stream alone holds more.
    step: usize,
    /// What a stream may hold to be filled in, alone in its batch when it holds
    /// more than `step`. A stream holding more is left to the payload path.
    stream: usize,
}

/// One backfill batch as read, with the session's write version at the read.
struct ReadBatch {
    write_version: i64,
    streams: EncodedStreams,
}

/// Reads and writes one batch of `backfill`'s session.
pub(super) fn backfill_step(
    connection: &mut Connection,
    backfill: &mut ProjectionBackfill,
) -> Result<BackfillStep, SessionError> {
    match read_batch(connection, backfill, &BACKFILL_LIMITS)? {
        Some(read) => write_batch(connection, backfill, read),
        None => Ok(BackfillStep::default()),
    }
}

/// The next batch of `backfill`'s session within `limits`, `None` once
/// nothing is left.
fn read_batch(
    connection: &mut Connection,
    backfill: &mut ProjectionBackfill,
    limits: &BackfillLimits,
) -> Result<Option<ReadBatch>, SessionError> {
    let read = connection.transaction()?;
    let batch = match write_version_of(&read, backfill.session_id)? {
        Some(write_version) => read_streams(&read, backfill, limits)?.map(|streams| ReadBatch {
            write_version,
            streams,
        }),
        None => None,
    };
    read.commit()?;
    backfill.finished = batch.is_none();
    Ok(batch)
}

/// Writes `read` unless the session was written since, or another connection
/// holds the write lock: a backfill never waits for one.
fn write_batch(
    connection: &mut Connection,
    backfill: &mut ProjectionBackfill,
    ReadBatch {
        write_version,
        streams,
    }: ReadBatch,
) -> Result<BackfillStep, SessionError> {
    let session_id = backfill.session_id;
    let mut timing = WriteTiming::start(BACKFILL_OPERATION, Some(session_id));
    timing.begin();
    let Some(transaction) = try_immediate(connection)? else {
        return Ok(DISCARDED_STEP);
    };
    timing.acquired();
    if write_version_of(&transaction, session_id)? != Some(write_version) {
        return Ok(DISCARDED_STEP);
    }
    let mut step = BackfillStep::default();
    for (stream, projection) in &streams {
        if let Some(projection) = projection {
            fill_stream_facts(&transaction, session_id, stream, projection)?;
            step.streams += 1;
        }
    }
    timing.count(step.streams, 0);
    timing.committing();
    transaction.commit()?;
    backfill.after_stream = streams.into_iter().last().map(|(stream, _)| stream);
    Ok(step)
}

/// An immediate transaction on `connection`, `None` when another connection
/// holds the write lock.
fn try_immediate(connection: &Connection) -> Result<Option<Transaction<'_>>, SessionError> {
    let wait: u32 = connection.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    let restore = BusyTimeout {
        connection,
        wait: Duration::from_millis(wait.into()),
    };
    connection.busy_timeout(Duration::ZERO)?;
    let begun = Transaction::new_unchecked(connection, TransactionBehavior::Immediate);
    drop(restore);
    match begun {
        Ok(transaction) => Ok(Some(transaction)),
        Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Puts a connection's busy timeout back to `wait` when dropped.
struct BusyTimeout<'a> {
    connection: &'a Connection,
    wait: Duration,
}

impl Drop for BusyTimeout<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.connection.busy_timeout(self.wait) {
            warn!(%error, wait_ms = self.wait.as_millis(), "{BUSY_TIMEOUT_NOT_RESTORED}");
        }
    }
}

fn write_version_of(
    connection: &Connection,
    session_id: SessionId,
) -> Result<Option<i64>, SessionError> {
    Ok(connection
        .query_row(
            "SELECT write_version FROM sessions WHERE id = ?1",
            params![session_id.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .optional()?)
}

/// The encoded facts of the next streams lacking them, each decoded whole,
/// `None` once no stream lacks them. The first stream is read up to the
/// stream limit and ends the batch when it holds more than the step limit;
/// the rest share the step limit. A first stream past the stream limit is
/// passed over and left to the payload path.
fn read_streams(
    connection: &Connection,
    backfill: &ProjectionBackfill,
    limits: &BackfillLimits,
) -> Result<Option<EncodedStreams>, SessionError> {
    let session_id = backfill.session_id.as_bytes();
    let streams: Vec<String> = connection
        .prepare_cached(
            "SELECT subagent_id FROM subagent_streams \
             WHERE session_id = ?1 AND projection IS NULL AND (?2 IS NULL OR subagent_id > ?2) \
             ORDER BY subagent_id LIMIT ?3",
        )?
        .query_map(
            params![
                session_id.as_slice(),
                backfill.after_stream,
                to_i64(BACKFILL_STREAMS, PROJECTION_FIELD)?
            ],
            |row| row.get(0),
        )?
        .collect::<Result<_, _>>()?;
    if streams.is_empty() {
        return Ok(None);
    }
    let mut statement = connection.prepare_cached(
        "SELECT byte_count, payload FROM subagent_history_items \
         WHERE session_id = ?1 AND subagent_id = ?2 ORDER BY ordinal",
    )?;
    let mut read = Vec::new();
    let mut bytes: usize = 0;
    for stream in streams {
        let first = read.is_empty();
        let limit = if first { limits.stream } else { limits.step };
        let mut rows = statement.query(params![session_id.as_slice(), stream])?;
        let mut facts = Some(StreamFacts::default());
        let mut count = 0;
        let mut whole = true;
        while facts.is_some()
            && let Some(row) = rows.next()?
        {
            let size = from_i64_usize(row.get(0)?, STREAM_BYTES_FIELD)?;
            if bytes.saturating_add(size) > limit {
                whole = false;
                break;
            }
            bytes += size;
            count += 1;
            let stored: Vec<u8> = row.get(1)?;
            add_facts(
                &mut facts,
                &decompress_payload(&stored, STREAM_PAYLOAD_FIELD)?,
            );
        }
        if !whole {
            if first {
                read.push((stream, None));
            }
            break;
        }
        let projection = facts
            .map(|facts| encode_projection(&facts, count))
            .transpose()?;
        read.push((stream, projection));
        if bytes >= limits.step {
            break;
        }
    }
    Ok(Some(read))
}

fn fill_stream_facts(
    connection: &Connection,
    session_id: SessionId,
    stream: &str,
    projection: &str,
) -> Result<(), SessionError> {
    connection
        .prepare_cached(
            "UPDATE subagent_streams SET projection = ?3 \
             WHERE session_id = ?1 AND subagent_id = ?2 AND projection IS NULL",
        )?
        .execute(params![
            session_id.as_bytes().as_slice(),
            stream,
            projection
        ])?;
    Ok(())
}

#[cfg(any(test, debug_assertions))]
pub(super) fn forget(connection: &Connection, session_id: SessionId) -> Result<(), SessionError> {
    connection.execute(
        "UPDATE subagent_streams SET projection = NULL WHERE session_id = ?1",
        params![session_id.as_bytes().as_slice()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use std::time::{Duration, Instant};

    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        BACKFILL_LIMITS, BACKFILL_STREAMS, BackfillLimits, ProjectionBackfill, StreamFacts,
        decode_stream_facts, read_batch, stored_facts, write_batch,
    };
    use crate::id::{ItemId, MessageId, SessionId};
    use crate::sessions::database::AGENT_HOLDER_VERSION;
    use crate::sessions::database::tests::{schema_objects, state_dir};
    use crate::sessions::{ProjectedRows, Session, SessionDatabase, SessionOpenRetry, SessionRows};

    const MODEL: &str = "test/model";
    const CWD: &str = "/project";
    const TASK_CALL: &str = "call-task";
    const NESTED_CALL: &str = "call-task:child";
    const BATCH_CALL: &str = "batch:1";
    const RETAINED_TASK: &str = "call-retained";
    const SIBLING_STREAM: &str = "call-sibling";
    const SIBLING_CALL: &str = "call-read";
    const APPENDED_CALL: &str = "call-appended";
    const PLAIN_STREAM: &str = "call-plain";
    const TASK_TOOL: &str = "task";
    const BATCH_TOOL: &str = "batch";
    const READ_TOOL: &str = "read";
    const TOOL_CALL: &str = "tool_call";
    const TOOL_RESULT: &str = "tool_result";
    const USER: &str = "user";
    const ASSISTANT_TEXT: &str = "assistant_text";
    const STREAMS_PAST_A_BATCH: usize = 20;
    const BACKFILL_STEP_LIMIT: usize = 64;
    const FACTS_AS_DECODED: &str = "a stream's stored facts must be those its items decode to";
    const BACKFILL_RESTORES: &str = "a backfill must store what saves store";
    const BACKFILL_BOUNDED: &str = "a backfill step must fill a bounded batch";
    const BACKFILL_ENDS: &str = "a backfill must finish";
    const SAME_PROJECTIONS: &str =
        "a projecting load must project the same whether the record keeps facts or not";
    const STALE_READ_DISCARDED: &str =
        "a backfill read the session was written after must write nothing";
    const UNFILLED_STREAM_KEPT_EMPTY: &str =
        "an append to a stream without facts must leave its facts to the backfill";
    const MIGRATED_EMPTY: &str = "a migrated record must hold no facts until they are filled in";
    const MIGRATED_MATCHES_FRESH: &str = "a migrated database must have the fresh schema";
    const PAYLOADS_KEPT: &str = "the migration must leave every payload as it was";
    const NO_HISTORY_NO_FACTS: &str = "an item that is no history item must leave its stream bare";
    const UNDER_ANY_ROW: usize = 1;
    const LAST_ROW_WEIGHED: &str =
        "a batch must not read a row that takes it past its limit, unless it is the first";
    const OVERSIZED_PASSED_OVER: &str =
        "a stream past a backfill's stream limit must be left to the payload path";
    const OVERSIZED_FILLED_ALONE: &str =
        "a stream past a backfill's step limit must be filled in a batch of its own";
    const NEVER_WAITS: &str = "a backfill must not wait for another connection's write lock";
    const STALE_FACTS_TRUSTED: &str =
        "a projecting load must not trust facts a same-length rewrite made stale";

    type ValueSession = Session<Value, Value, Value>;
    type StreamsFacts = Vec<(String, Option<(StreamFacts, usize)>)>;

    #[derive(Clone, Copy, Debug)]
    enum Edit {
        Nothing,
        Append,
        Rewrite,
        RewriteUnread,
        SameLengthRewrite,
        SameLengthRewriteUnread,
        NewStream,
        FullSaveWithUnread,
    }

    fn item(body: Value) -> Value {
        let mut item = json!({
            "id": ItemId::generate().to_string(),
            "parent_id": ItemId::generate().to_string(),
            "group_id": MessageId::generate().to_string(),
        });
        if let (Some(item), Value::Object(body)) = (item.as_object_mut(), body) {
            item.extend(body);
        }
        item
    }

    fn prompt() -> Value {
        item(json!({ "type": USER, "text": "go", "origin": "turn" }))
    }

    fn call(call_id: &str, name: &str) -> Value {
        item(json!({ "type": TOOL_CALL, "call_id": call_id, "name": name, "input": {} }))
    }

    fn result(call_id: &str) -> Value {
        item(json!({
            "type": TOOL_RESULT, "call_id": call_id, "content": "done", "is_error": false,
        }))
    }

    fn summary(retained: &[&str]) -> Value {
        item(json!({
            "type": ASSISTANT_TEXT,
            "text": "summary",
            "state": "final",
            "supersedes": ItemId::generate().to_string(),
            "retained_subagent_ids": retained,
            "is_compaction_summary": true,
        }))
    }

    fn task_history() -> Vec<Value> {
        vec![
            prompt(),
            call(NESTED_CALL, BATCH_TOOL),
            call(BATCH_CALL, READ_TOOL),
            result(NESTED_CALL),
            summary(&[RETAINED_TASK]),
        ]
    }

    fn task_facts() -> StreamFacts {
        StreamFacts {
            calls: vec![
                (NESTED_CALL.into(), Some(BATCH_TOOL.into())),
                (BATCH_CALL.into(), Some(READ_TOOL.into())),
            ],
            results: vec![NESTED_CALL.into()],
            retained: vec![RETAINED_TASK.into()],
        }
    }

    /// A history as long as [`task_history`] that says other things of its calls.
    fn same_length_history() -> Vec<Value> {
        let history = vec![
            prompt(),
            call(APPENDED_CALL, READ_TOOL),
            result(APPENDED_CALL),
            prompt(),
            summary(&[]),
        ];
        assert_eq!(history.len(), task_history().len());
        history
    }

    fn stored_session() -> ValueSession {
        let mut session = Session::new(MODEL, CWD);
        for message in [
            prompt(),
            call(TASK_CALL, TASK_TOOL),
            result(TASK_CALL),
            summary(&[RETAINED_TASK]),
        ] {
            session.push_message(message);
        }
        session.set_subagent_messages(TASK_CALL.into(), task_history());
        session.set_subagent_messages(
            SIBLING_STREAM.into(),
            vec![call(SIBLING_CALL, READ_TOOL), result(SIBLING_CALL)],
        );
        session
    }

    fn saved(session: &ValueSession) -> (TempDir, SessionDatabase) {
        let (temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.save(session, None).unwrap();
        (temp, database)
    }

    fn retry(id: SessionId) -> SessionOpenRetry<'static> {
        SessionOpenRetry::new(id, &|_| unreachable!(), &|| false)
    }

    fn edit(database: &mut SessionDatabase, id: SessionId, edit: Edit) {
        let (mut session, cursor) = match edit {
            Edit::Nothing => return,
            Edit::RewriteUnread | Edit::SameLengthRewriteUnread | Edit::FullSaveWithUnread => {
                database
                    .load_selective_for_session::<Value, Value, Value>(id, &retry(id), |_| {
                        SessionRows::default()
                    })
                    .unwrap()
            }
            Edit::Append | Edit::Rewrite | Edit::SameLengthRewrite | Edit::NewStream => database
                .load_with_cursor::<Value, Value, Value>(id)
                .unwrap(),
        };
        match edit {
            Edit::Nothing => {}
            Edit::Append => {
                let mut items = session.subagent_messages()[TASK_CALL].to_vec();
                items.push(call(APPENDED_CALL, TASK_TOOL));
                session.set_subagent_messages(TASK_CALL.into(), items);
                session.push_message(prompt());
            }
            Edit::Rewrite | Edit::RewriteUnread => session
                .set_subagent_messages(TASK_CALL.into(), vec![call(APPENDED_CALL, READ_TOOL)]),
            Edit::SameLengthRewrite | Edit::SameLengthRewriteUnread => {
                session.set_subagent_messages(TASK_CALL.into(), same_length_history());
            }
            Edit::NewStream => session
                .set_subagent_messages(APPENDED_CALL.into(), vec![call(APPENDED_CALL, READ_TOOL)]),
            Edit::FullSaveWithUnread => {
                assert!(session.is_deferred_stream(TASK_CALL));
                session.push_message(prompt());
                database.save(&session, None).unwrap();
                return;
            }
        }
        database.save(&session, Some(&cursor)).unwrap();
    }

    fn streams(database: &SessionDatabase, id: SessionId) -> Vec<String> {
        database
            .connection
            .prepare(
                "SELECT subagent_id FROM subagent_streams WHERE session_id = ?1 \
                 ORDER BY subagent_id",
            )
            .unwrap()
            .query_map(params![id.as_bytes().as_slice()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn stored(database: &SessionDatabase, id: SessionId) -> StreamsFacts {
        streams(database, id)
            .into_iter()
            .map(|stream| {
                let facts = stored_facts(&database.connection, id, &stream).unwrap();
                (stream, facts)
            })
            .collect()
    }

    fn decoded(database: &SessionDatabase, id: SessionId) -> StreamsFacts {
        let streams = streams(database, id);
        let mut decoded: HashMap<String, (StreamFacts, usize)> =
            decode_stream_facts(&database.connection, id, &streams)
                .unwrap()
                .into_iter()
                .map(|(stream, count, facts)| (stream, (facts, count)))
                .collect();
        streams
            .into_iter()
            .map(|stream| {
                let facts = decoded.remove(&stream).unwrap_or_default();
                (stream, Some(facts))
            })
            .collect()
    }

    fn main_payloads(database: &SessionDatabase, id: SessionId) -> Vec<Vec<u8>> {
        database
            .connection
            .prepare(
                "SELECT payload FROM main_history_items WHERE session_id = ?1 ORDER BY ordinal",
            )
            .unwrap()
            .query_map(params![id.as_bytes().as_slice()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn stream_payloads(database: &SessionDatabase, id: SessionId) -> Vec<Vec<u8>> {
        database
            .connection
            .prepare(
                "SELECT payload FROM subagent_history_items WHERE session_id = ?1 \
                 ORDER BY subagent_id, ordinal",
            )
            .unwrap()
            .query_map(params![id.as_bytes().as_slice()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn assert_complete(database: &SessionDatabase, id: SessionId) {
        assert_eq!(
            stored(database, id),
            decoded(database, id),
            "{FACTS_AS_DECODED}"
        );
    }

    fn backfill(database: &mut SessionDatabase, backfill: &mut ProjectionBackfill) {
        for _ in 0..BACKFILL_STEP_LIMIT {
            if backfill.is_finished() {
                return;
            }
            database.backfill_projections(backfill).unwrap();
        }
        panic!("{BACKFILL_ENDS}");
    }

    fn filled(database: &mut SessionDatabase, id: SessionId) {
        backfill(database, &mut ProjectionBackfill::new(id));
    }

    fn projected(
        database: &SessionDatabase,
        id: SessionId,
    ) -> (HashMap<String, StreamFacts>, bool) {
        let projected = database
            .load_projecting_for_session::<Value, Value, Value, StreamFacts>(
                id,
                &retry(id),
                |session, _| ProjectedRows {
                    rows: SessionRows::default(),
                    projected: session.deferred_streams().cloned().collect(),
                },
            )
            .unwrap();
        (projected.projections, projected.unfilled)
    }

    #[test_case(Edit::Nothing ; "full_save")]
    #[test_case(Edit::Append ; "delta_append")]
    #[test_case(Edit::Rewrite ; "targeted_rewrite")]
    #[test_case(Edit::RewriteUnread ; "rewrite_of_an_unread_stream")]
    #[test_case(Edit::SameLengthRewrite ; "same_length_rewrite")]
    #[test_case(Edit::SameLengthRewriteUnread ; "same_length_rewrite_of_an_unread_stream")]
    #[test_case(Edit::NewStream ; "new_stream")]
    #[test_case(Edit::FullSaveWithUnread ; "full_save_keeping_an_unread_stream")]
    fn every_save_stores_the_facts_of_what_it_writes(change: Edit) {
        let session = stored_session();
        let (_temp, mut database) = saved(&session);

        edit(&mut database, session.id, change);

        assert_complete(&database, session.id);
    }

    #[test]
    fn saved_facts_say_what_the_items_do() {
        let session = stored_session();
        let (_temp, database) = saved(&session);

        let stored = stored_facts(&database.connection, session.id, TASK_CALL).unwrap();

        assert_eq!(
            stored,
            Some((task_facts(), task_history().len())),
            "{FACTS_AS_DECODED}"
        );
    }

    #[test_case(false ; "in_one_run")]
    #[test_case(true ; "resumed_after_a_restart")]
    fn a_backfill_stores_what_saves_store(restarted: bool) {
        let mut session = stored_session();
        for extra in 0..STREAMS_PAST_A_BATCH {
            let stream = format!("call-extra-{extra}");
            let call_id = format!("{stream}:read");
            session.set_subagent_messages(stream, vec![call(&call_id, READ_TOOL)]);
        }
        let (_temp, mut database) = saved(&session);
        let saved = stored(&database, session.id);
        database.forget_projections(session.id).unwrap();

        let mut run = ProjectionBackfill::new(session.id);
        let first = database.backfill_projections(&mut run).unwrap();
        if restarted {
            run = ProjectionBackfill::new(session.id);
        }
        backfill(&mut database, &mut run);

        assert_eq!(first.streams, BACKFILL_STREAMS, "{BACKFILL_BOUNDED}");
        assert_eq!(stored(&database, session.id), saved, "{BACKFILL_RESTORES}");
    }

    #[test]
    fn a_backfill_read_written_over_writes_nothing() {
        let session = stored_session();
        let (_temp, mut database) = saved(&session);
        database.forget_projections(session.id).unwrap();
        let mut run = ProjectionBackfill::new(session.id);
        let read = read_batch(&mut database.connection, &mut run, &BACKFILL_LIMITS)
            .unwrap()
            .unwrap();
        edit(&mut database, session.id, Edit::Append);
        let written = stored(&database, session.id);

        let step = write_batch(&mut database.connection, &mut run, read).unwrap();

        assert!(step.discarded, "{STALE_READ_DISCARDED}");
        assert_eq!(
            stored(&database, session.id),
            written,
            "{STALE_READ_DISCARDED}"
        );
        backfill(&mut database, &mut run);
        assert_complete(&database, session.id);
    }

    #[test_case(BACKFILL_LIMITS.stream, true ; "filled_in_alone")]
    #[test_case(UNDER_ANY_ROW, false ; "past_its_stream_limit_left_to_the_payload_path")]
    fn a_backfill_reads_a_stream_past_its_step_limit_alone(
        stream_limit: usize,
        filled_alone: bool,
    ) {
        let session = stored_session();
        let (_temp, mut database) = saved(&session);
        let mut expected = stored(&database, session.id);
        database.forget_projections(session.id).unwrap();
        let mut run = ProjectionBackfill::new(session.id);
        let limits = BackfillLimits {
            step: UNDER_ANY_ROW,
            stream: stream_limit,
        };
        let read = read_batch(&mut database.connection, &mut run, &limits)
            .unwrap()
            .unwrap();
        let message = if filled_alone {
            OVERSIZED_FILLED_ALONE
        } else {
            OVERSIZED_PASSED_OVER
        };

        let step = write_batch(&mut database.connection, &mut run, read).unwrap();
        let after_step = stored(&database, session.id);
        backfill(&mut database, &mut run);

        let (oversized, facts) = &mut expected[0];
        assert_eq!(oversized, SIBLING_STREAM, "{message}");
        if !filled_alone {
            *facts = None;
        }
        assert_eq!(step.streams, usize::from(filled_alone), "{message}");
        assert_eq!(
            after_step,
            vec![expected[0].clone(), (expected[1].0.clone(), None)],
            "{message}"
        );
        assert_eq!(
            stored(&database, session.id),
            expected,
            "{BACKFILL_RESTORES}"
        );
        assert_eq!(
            projected(&database, session.id).1,
            !filled_alone,
            "{message}"
        );
    }

    fn stream_bytes(database: &SessionDatabase, id: SessionId, stream: &str) -> usize {
        database
            .connection
            .query_row(
                "SELECT sum(byte_count) FROM subagent_history_items \
                 WHERE session_id = ?1 AND subagent_id = ?2",
                params![id.as_bytes().as_slice(), stream],
                |row| row.get::<_, i64>(0),
            )
            .map(|bytes| usize::try_from(bytes).unwrap())
            .unwrap()
    }

    #[test_case(|first, _| BackfillLimits { step: UNDER_ANY_ROW, stream: first }, [true, false] ; "a_first_stream_at_its_cap")]
    #[test_case(|first, _| BackfillLimits { step: UNDER_ANY_ROW, stream: first - 1 }, [false, false] ; "a_first_stream_whose_last_row_crosses_its_cap")]
    #[test_case(|first, second| BackfillLimits { step: first + second, stream: first }, [true, true] ; "a_later_stream_within_the_step")]
    #[test_case(|first, second| BackfillLimits { step: first + second - 1, stream: first }, [true, false] ; "a_later_stream_whose_last_row_crosses_the_step")]
    fn a_batch_reads_a_stream_only_when_its_last_row_fits(
        limits: fn(usize, usize) -> BackfillLimits,
        filled: [bool; 2],
    ) {
        let session = stored_session();
        let (_temp, mut database) = saved(&session);
        let saved_facts = stored(&database, session.id);
        database.forget_projections(session.id).unwrap();
        let limits = limits(
            stream_bytes(&database, session.id, SIBLING_STREAM),
            stream_bytes(&database, session.id, TASK_CALL),
        );
        let mut run = ProjectionBackfill::new(session.id);
        let read = read_batch(&mut database.connection, &mut run, &limits)
            .unwrap()
            .unwrap();

        write_batch(&mut database.connection, &mut run, read).unwrap();

        let expected: StreamsFacts = saved_facts
            .into_iter()
            .zip(filled)
            .map(|((stream, facts), filled)| (stream, facts.filter(|_| filled)))
            .collect();
        assert_eq!(
            stored(&database, session.id),
            expected,
            "{LAST_ROW_WEIGHED}"
        );
    }

    #[test]
    fn a_backfill_gives_up_its_step_while_another_connection_writes() {
        let session = stored_session();
        let (_temp, mut database) = saved(&session);
        database.forget_projections(session.id).unwrap();
        let path = database.connection.path().unwrap().to_owned();
        let writer = Connection::open(path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let waits = busy_timeout(&database);
        let mut run = ProjectionBackfill::new(session.id);

        let started = Instant::now();
        let step = database.backfill_projections(&mut run).unwrap();
        let took = started.elapsed();
        writer.execute_batch("ROLLBACK").unwrap();

        assert!(step.discarded && took < waits, "{NEVER_WAITS}");
        assert_eq!(busy_timeout(&database), waits, "{NEVER_WAITS}");
        filled(&mut database, session.id);
        assert_complete(&database, session.id);
    }

    fn busy_timeout(database: &SessionDatabase) -> Duration {
        let millis: u32 = database
            .connection
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap();
        Duration::from_millis(millis.into())
    }

    #[test]
    fn a_same_length_rewrite_leaves_no_stale_facts_to_trust() {
        let session = stored_session();
        let (_temp, mut database) = saved(&session);

        edit(&mut database, session.id, Edit::SameLengthRewriteUnread);

        let (projections, ..) = projected(&database, session.id);
        database.forget_projections(session.id).unwrap();
        let (decoded, ..) = projected(&database, session.id);
        assert_ne!(
            projections[TASK_CALL],
            task_facts(),
            "{STALE_FACTS_TRUSTED}"
        );
        assert_eq!(projections, decoded, "{STALE_FACTS_TRUSTED}");
    }

    #[test]
    fn an_append_to_a_stream_without_facts_leaves_them_to_the_backfill() {
        let session = stored_session();
        let (_temp, mut database) = saved(&session);
        database.forget_projections(session.id).unwrap();

        edit(&mut database, session.id, Edit::Append);

        let task = stored_facts(&database.connection, session.id, TASK_CALL).unwrap();
        assert_eq!(task, None, "{UNFILLED_STREAM_KEPT_EMPTY}");
        filled(&mut database, session.id);
        assert_complete(&database, session.id);
    }

    #[test]
    fn a_projecting_load_projects_the_same_with_facts_or_without() {
        let session = stored_session();
        let (_temp, mut database) = saved(&session);
        let (with_facts, unfilled) = projected(&database, session.id);
        database.forget_projections(session.id).unwrap();
        let (without_facts, forgotten) = projected(&database, session.id);
        filled(&mut database, session.id);
        let (refilled, refilled_unfilled) = projected(&database, session.id);

        assert_eq!(with_facts, without_facts, "{SAME_PROJECTIONS}");
        assert_eq!(with_facts, refilled, "{SAME_PROJECTIONS}");
        assert_eq!(with_facts[TASK_CALL], task_facts(), "{SAME_PROJECTIONS}");
        assert_eq!(
            (unfilled, forgotten, refilled_unfilled),
            (false, true, false),
            "{SAME_PROJECTIONS}"
        );
    }

    #[test]
    fn items_that_are_no_history_items_keep_no_facts() {
        let mut session: ValueSession = Session::new(MODEL, CWD);
        session.set_subagent_messages(PLAIN_STREAM.into(), vec![json!({ "text": "plain" })]);
        let (_temp, mut database) = saved(&session);

        filled(&mut database, session.id);

        assert_eq!(
            stored(&database, session.id),
            [(PLAIN_STREAM.to_owned(), None)],
            "{NO_HISTORY_NO_FACTS}"
        );
    }

    #[test]
    fn migrating_from_88_keeps_payloads_and_leaves_facts_to_the_backfill() {
        let (_temp, state_dir) = state_dir();
        let session = stored_session();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.save(&session, None).unwrap();
        let fresh = schema_objects(&database);
        let payloads = (
            main_payloads(&database, session.id),
            stream_payloads(&database, session.id),
        );
        let saved = stored(&database, session.id);
        database
            .connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", AGENT_HOLDER_VERSION)
            .unwrap();
        drop(database);

        let mut migrated = SessionDatabase::open_state(&state_dir).unwrap();

        assert_eq!(schema_objects(&migrated), fresh, "{MIGRATED_MATCHES_FRESH}");
        assert_eq!(
            (
                main_payloads(&migrated, session.id),
                stream_payloads(&migrated, session.id)
            ),
            payloads,
            "{PAYLOADS_KEPT}"
        );
        assert!(
            stored(&migrated, session.id)
                .iter()
                .all(|(_, facts)| facts.is_none()),
            "{MIGRATED_EMPTY}"
        );
        assert!(projected(&migrated, session.id).1, "{MIGRATED_EMPTY}");
        filled(&mut migrated, session.id);
        assert_eq!(stored(&migrated, session.id), saved, "{BACKFILL_RESTORES}");
    }
}
