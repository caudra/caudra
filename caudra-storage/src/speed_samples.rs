use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::columns::{UnknownVariant, text_enum};
use crate::sessions::{RuntimeRetry, SessionDatabase, SessionError, from_i64, to_i64};
use crate::{StateClass, StateDir, StorageError};

pub const SAMPLE_RESENT: u32 = 1;
pub const SAMPLE_PROMPT_PROGRESS: u32 = 2;
/// The reply arrived whole, so it times only its total.
pub const SAMPLE_UNSTREAMED: u32 = 4;
/// Samples an endpoint keeps. Past it, samples of like shape merge until
/// [`THINNED_SAMPLES_PER_ENDPOINT`] remain, so a burst of one kind of request
/// never pushes out the others.
pub const MAX_SAMPLES_PER_ENDPOINT: usize = 10_000;
pub const THINNED_SAMPLES_PER_ENDPOINT: usize = 9_000;
/// Requests in flight past which samples count as alike.
const MAX_CELL_IN_FLIGHT: u32 = 4;
/// Bits of a cell number for one token count's order of magnitude.
const MAGNITUDE_BITS: u32 = 6;
pub const MAX_ENDPOINTS: usize = 256;
pub const MAX_SAMPLE_AGE: Duration = Duration::from_secs(180 * 24 * 60 * 60);
const APPEND: &str = "speed sample append";
const OUTCOME: &str = "outcome";
const RECORDED: &str = "recorded_at";
const KIND: &str = "kind";
const RESET: &str = "speed endpoint reset";
const UPSERT_ENDPOINT: &str = "INSERT INTO speed_endpoints (kind, provider, origin, tier, model, fast, last_used) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(kind, provider, origin, tier, model, fast) DO UPDATE \
    SET last_used = max(last_used, excluded.last_used) RETURNING id";
const INSERT_SAMPLE: &str = "INSERT INTO speed_samples (endpoint, recorded_at, purpose, effort, outcome, \
    flags, in_flight, head_us, first_event_us, first_content_us, first_visible_us, last_content_us, done_us, \
    content_events, thinking_bytes, input, cache_read, cache_write, output, reasoning, predicted_ttft_us, \
    predicted_total_us, visible_bytes, responses) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, \
    ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)";
const LATEST_RESET: &str = "SELECT max(reset_at) FROM speed_resets WHERE kind IS NULL OR (kind = ?1 \
    AND provider = ?2 AND origin = ?3 AND tier = ?4 AND model = ?5 AND fast = ?6)";
const FORGET_RESET: &str = "DELETE FROM speed_resets WHERE (kind, provider, origin, tier, model, fast) = \
    (SELECT kind, provider, origin, tier, model, fast FROM speed_endpoints WHERE id = ?1)";
const RECORD_RESET: &str = "INSERT INTO speed_resets (kind, provider, origin, tier, model, fast, reset_at) \
    SELECT kind, provider, origin, tier, model, fast, ?2 FROM speed_endpoints WHERE id = ?1";
const COUNT_SAMPLES: &str = "SELECT count(*) FROM speed_samples WHERE endpoint = ?1";
const SHAPES: &str = "SELECT id, recorded_at, outcome, flags, in_flight, thinking_bytes, input, cache_read, \
    cache_write, output, reasoning, responses FROM speed_samples WHERE endpoint = ?1";
const MERGE_SAMPLE: &str = "UPDATE speed_samples SET responses = responses + \
    (SELECT responses FROM speed_samples WHERE id = ?1) WHERE id = ?2";
const DROP_SAMPLE: &str = "DELETE FROM speed_samples WHERE id = ?1";
const PRUNE_ENDPOINTS: &str = "DELETE FROM speed_endpoints WHERE id IN (SELECT id FROM speed_endpoints \
    ORDER BY last_used DESC, id DESC LIMIT -1 OFFSET ?1)";

pub(crate) const TABLES: &str = r#"
CREATE TABLE speed_endpoints (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK(kind IN ('chat', 'decision')),
    provider TEXT NOT NULL,
    origin TEXT NOT NULL,
    tier TEXT NOT NULL,
    model TEXT NOT NULL,
    fast INTEGER NOT NULL CHECK(fast IN (0, 1)),
    last_used INTEGER NOT NULL CHECK(last_used >= 0),
    UNIQUE(kind, provider, origin, tier, model, fast)
) STRICT;
CREATE INDEX speed_endpoints_recency ON speed_endpoints(last_used);
CREATE TABLE speed_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    endpoint INTEGER NOT NULL REFERENCES speed_endpoints(id) ON DELETE CASCADE,
    recorded_at INTEGER NOT NULL CHECK(recorded_at >= 0),
    purpose TEXT,
    effort TEXT,
    outcome INTEGER NOT NULL CHECK(outcome IN (0, 1, 2)),
    flags INTEGER NOT NULL CHECK(flags >= 0),
    in_flight INTEGER NOT NULL DEFAULT 1 CHECK(in_flight >= 1),
    head_us INTEGER CHECK(head_us >= 0),
    first_event_us INTEGER CHECK(first_event_us >= 0),
    first_content_us INTEGER CHECK(first_content_us >= 0),
    first_visible_us INTEGER CHECK(first_visible_us >= 0),
    last_content_us INTEGER CHECK(last_content_us >= 0),
    done_us INTEGER NOT NULL CHECK(done_us >= 0),
    content_events INTEGER NOT NULL CHECK(content_events >= 0),
    thinking_bytes INTEGER NOT NULL CHECK(thinking_bytes >= 0),
    input INTEGER NOT NULL CHECK(input >= 0),
    cache_read INTEGER NOT NULL CHECK(cache_read >= 0),
    cache_write INTEGER NOT NULL CHECK(cache_write >= 0),
    output INTEGER NOT NULL CHECK(output >= 0),
    reasoning INTEGER NOT NULL CHECK(reasoning >= 0),
    predicted_ttft_us INTEGER CHECK(predicted_ttft_us >= 0),
    predicted_total_us INTEGER CHECK(predicted_total_us >= 0)
) STRICT;
CREATE INDEX speed_samples_recency ON speed_samples(endpoint, recorded_at);
CREATE INDEX speed_samples_age ON speed_samples(recorded_at);
CREATE TABLE speed_resets (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT CHECK(kind IN ('chat', 'decision')),
    provider TEXT,
    origin TEXT,
    tier TEXT,
    model TEXT,
    fast INTEGER CHECK(fast IN (0, 1)),
    reset_at INTEGER NOT NULL CHECK(reset_at >= 0),
    CHECK((kind IS NULL) = (provider IS NULL) AND (kind IS NULL) = (origin IS NULL)
        AND (kind IS NULL) = (tier IS NULL) AND (kind IS NULL) = (model IS NULL)
        AND (kind IS NULL) = (fast IS NULL))
) STRICT;
CREATE INDEX speed_resets_endpoint ON speed_resets(kind, provider, origin, tier, model, fast);
"#;

/// Schema 80: how many bytes of text and tool calls a response streamed, and
/// how many responses a sample stands for once samples of like shape merged.
pub(crate) const RESPONSES_COLUMNS: &str = "
ALTER TABLE speed_samples ADD COLUMN visible_bytes INTEGER CHECK(visible_bytes >= 0);
ALTER TABLE speed_samples ADD COLUMN responses INTEGER NOT NULL DEFAULT 1 CHECK(responses >= 1);
";

text_enum! {
    EndpointKind as "speed endpoint kind" {
        Chat = "chat",
        Decision = "decision",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SpeedEndpoint {
    pub kind: EndpointKind,
    pub provider: String,
    pub origin: String,
    pub tier: String,
    pub model: String,
    pub fast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SampleOutcome {
    Completed,
    Errored,
    Cancelled,
}

impl SampleOutcome {
    fn code(&self) -> i64 {
        match self {
            Self::Completed => 0,
            Self::Errored => 1,
            Self::Cancelled => 2,
        }
    }

    fn from_code(value: i64) -> Result<Self, SessionError> {
        match value {
            0 => Ok(Self::Completed),
            1 => Ok(Self::Errored),
            2 => Ok(Self::Cancelled),
            other => Err(SessionError::CorruptDatabaseValue {
                field: OUTCOME,
                reason: other.to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeedSample {
    pub endpoint: SpeedEndpoint,
    pub recorded_at_ms: u64,
    pub purpose: Option<String>,
    pub effort: Option<String>,
    pub outcome: SampleOutcome,
    pub flags: u32,
    /// Requests to the endpoint this process had in flight when it was
    /// sent, counting itself.
    pub in_flight: u32,
    pub head_us: Option<u64>,
    pub first_event_us: Option<u64>,
    pub first_content_us: Option<u64>,
    /// The first content that was not reasoning: text or a tool call.
    pub first_visible_us: Option<u64>,
    pub last_content_us: Option<u64>,
    pub done_us: u64,
    pub content_events: u32,
    pub thinking_bytes: u64,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
    pub predicted_ttft_us: Option<u64>,
    pub predicted_total_us: Option<u64>,
    /// Bytes of text and tool calls streamed; `None` when not counted.
    pub visible_bytes: Option<u64>,
    /// Responses of like shape this sample stands for, itself included.
    pub responses: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEndpoint {
    pub id: i64,
    pub endpoint: SpeedEndpoint,
    pub last_used_ms: u64,
    /// Responses timed, counting each sample by the responses it stands for.
    pub samples: u64,
    /// Rises with every sample stored, so with `samples` it tells whether the
    /// endpoint's samples changed.
    pub newest_sample: i64,
}

/// Samples recorded at or before `reset_at_ms` of `endpoint`, or of every
/// endpoint when `None`, are gone and never stored again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeedReset {
    /// Rises with every reset, never reused.
    pub generation: i64,
    pub endpoint: Option<SpeedEndpoint>,
    pub reset_at_ms: u64,
}

pub struct SpeedSamples {
    database: SessionDatabase,
}

impl SpeedSamples {
    pub fn open(state: &StateDir) -> Result<Self, SessionError> {
        Ok(Self {
            database: SessionDatabase::open_state(&state.for_class(StateClass::Persistent))?,
        })
    }

    /// Returns `None` when no database exists, without creating one.
    pub fn open_read_only(state: &StateDir) -> Result<Option<Self>, SessionError> {
        match SessionDatabase::open_read_only(&state.for_class(StateClass::Persistent)) {
            Ok(database) => Ok(Some(Self { database })),
            Err(SessionError::Storage(StorageError::NotFound(_))) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn append(&self, sample: &SpeedSample) -> Result<(), SessionError> {
        self.database
            .runtime_transaction(&RuntimeRetry::new(None, &|| false), APPEND, None, |tx| {
                insert(tx, sample)
            })
    }

    pub fn endpoints(&self) -> Result<Vec<StoredEndpoint>, SessionError> {
        let mut statement = self.database.connection().prepare(
            "SELECT e.*, (SELECT coalesce(sum(responses), 0) FROM speed_samples WHERE endpoint = e.id) AS samples, \
             (SELECT coalesce(max(id), 0) FROM speed_samples WHERE endpoint = e.id) AS newest_sample \
             FROM speed_endpoints AS e ORDER BY last_used DESC, id DESC",
        )?;
        let mut rows = statement.query([])?;
        let mut endpoints = Vec::new();
        while let Some(row) = rows.next()? {
            endpoints.push(StoredEndpoint {
                id: row.get("id")?,
                endpoint: endpoint(row)?,
                last_used_ms: unsigned(row, "last_used")?,
                samples: unsigned(row, "samples")?,
                newest_sample: row.get("newest_sample")?,
            });
        }
        Ok(endpoints)
    }

    pub fn newest(&self, endpoint_id: i64, limit: usize) -> Result<Vec<SpeedSample>, SessionError> {
        let mut statement = self.database.connection().prepare(
            "SELECT s.*, e.kind, e.provider, e.origin, e.tier, e.model, e.fast FROM speed_samples AS s \
             JOIN speed_endpoints AS e ON e.id = s.endpoint WHERE s.endpoint = ?1 \
             ORDER BY s.recorded_at DESC, s.id DESC LIMIT ?2",
        )?;
        let mut rows = statement.query(params![
            endpoint_id,
            to_i64(limit.min(MAX_SAMPLES_PER_ENDPOINT), "limit")?
        ])?;
        let mut samples = Vec::new();
        while let Some(row) = rows.next()? {
            samples.push(SpeedSample {
                endpoint: endpoint(row)?,
                recorded_at_ms: unsigned(row, RECORDED)?,
                purpose: row.get("purpose")?,
                effort: row.get("effort")?,
                outcome: SampleOutcome::from_code(row.get(OUTCOME)?)?,
                flags: row.get("flags")?,
                in_flight: row.get("in_flight")?,
                head_us: optional_unsigned(row, "head_us")?,
                first_event_us: optional_unsigned(row, "first_event_us")?,
                first_content_us: optional_unsigned(row, "first_content_us")?,
                first_visible_us: optional_unsigned(row, "first_visible_us")?,
                last_content_us: optional_unsigned(row, "last_content_us")?,
                done_us: unsigned(row, "done_us")?,
                content_events: row.get("content_events")?,
                thinking_bytes: unsigned(row, "thinking_bytes")?,
                input: unsigned(row, "input")?,
                cache_read: unsigned(row, "cache_read")?,
                cache_write: unsigned(row, "cache_write")?,
                output: unsigned(row, "output")?,
                reasoning: unsigned(row, "reasoning")?,
                predicted_ttft_us: optional_unsigned(row, "predicted_ttft_us")?,
                predicted_total_us: optional_unsigned(row, "predicted_total_us")?,
                visible_bytes: optional_unsigned(row, "visible_bytes")?,
                responses: row.get("responses")?,
            });
        }
        Ok(samples)
    }

    /// Removes the endpoint and keeps its samples recorded until
    /// `reset_at_ms` from coming back, such as ones another process still
    /// holds. Returns whether the endpoint existed.
    pub fn reset(&self, endpoint_id: i64, reset_at_ms: u64) -> Result<bool, SessionError> {
        let reset_at = to_i64(reset_at_ms, RESET)?;
        self.write(|tx| {
            tx.execute(FORGET_RESET, [endpoint_id])?;
            tx.execute(RECORD_RESET, params![endpoint_id, reset_at])?;
            Ok(tx.execute("DELETE FROM speed_endpoints WHERE id = ?1", [endpoint_id])? != 0)
        })
    }

    /// [`Self::reset`] for every endpoint, including ones whose first
    /// samples are still held. Returns the number of endpoints removed.
    pub fn reset_all(&self, reset_at_ms: u64) -> Result<u64, SessionError> {
        let reset_at = to_i64(reset_at_ms, RESET)?;
        self.write(|tx| {
            let removed = tx.execute("DELETE FROM speed_endpoints", [])?;
            tx.execute("DELETE FROM speed_resets", [])?;
            tx.execute(
                "INSERT INTO speed_resets (reset_at) VALUES (?1)",
                [reset_at],
            )?;
            Ok(removed as u64)
        })
    }

    /// Resets newer than `generation`, oldest first.
    pub fn resets_after(&self, generation: i64) -> Result<Vec<SpeedReset>, SessionError> {
        let mut statement = self
            .database
            .connection()
            .prepare("SELECT * FROM speed_resets WHERE id > ?1 ORDER BY id")?;
        let mut rows = statement.query([generation])?;
        let mut resets = Vec::new();
        while let Some(row) = rows.next()? {
            let global = row.get::<_, Option<String>>(KIND)?.is_none();
            resets.push(SpeedReset {
                generation: row.get("id")?,
                endpoint: if global { None } else { Some(endpoint(row)?) },
                reset_at_ms: unsigned(row, "reset_at")?,
            });
        }
        Ok(resets)
    }

    fn write<T>(
        &self,
        mut write: impl FnMut(&Connection) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        self.database
            .runtime_transaction(&RuntimeRetry::new(None, &|| false), RESET, None, |tx| {
                write(tx)
            })
    }
}

fn endpoint(row: &Row<'_>) -> Result<SpeedEndpoint, SessionError> {
    let kind: String = row.get(KIND)?;
    Ok(SpeedEndpoint {
        kind: kind
            .parse()
            .map_err(|error: UnknownVariant| SessionError::CorruptDatabaseValue {
                field: KIND,
                reason: error.to_string(),
            })?,
        provider: row.get("provider")?,
        origin: row.get("origin")?,
        tier: row.get("tier")?,
        model: row.get("model")?,
        fast: row.get("fast")?,
    })
}

fn unsigned(row: &Row<'_>, field: &'static str) -> Result<u64, SessionError> {
    from_i64(row.get(field)?, field)
}

fn optional_unsigned(row: &Row<'_>, field: &'static str) -> Result<Option<u64>, SessionError> {
    row.get::<_, Option<i64>>(field)?
        .map(|value| from_i64(value, field))
        .transpose()
}

fn optional_i64(value: Option<u64>, field: &'static str) -> Result<Option<i64>, SessionError> {
    value.map(|value| to_i64(value, field)).transpose()
}

pub(crate) fn insert(connection: &Connection, sample: &SpeedSample) -> Result<(), SessionError> {
    let key = &sample.endpoint;
    let recorded = to_i64(sample.recorded_at_ms, RECORDED)?;
    let reset_at: Option<i64> = connection.prepare_cached(LATEST_RESET)?.query_row(
        params![
            key.kind.as_str(),
            key.provider,
            key.origin,
            key.tier,
            key.model,
            key.fast
        ],
        |row| row.get(0),
    )?;
    if reset_at.is_some_and(|reset_at| recorded <= reset_at) {
        return Ok(());
    }
    let endpoint: i64 = connection.prepare_cached(UPSERT_ENDPOINT)?.query_row(
        params![
            key.kind.as_str(),
            key.provider,
            key.origin,
            key.tier,
            key.model,
            key.fast,
            recorded
        ],
        |row| row.get(0),
    )?;
    connection.prepare_cached(INSERT_SAMPLE)?.execute(params![
        endpoint,
        recorded,
        sample.purpose,
        sample.effort,
        sample.outcome.code(),
        sample.flags,
        sample.in_flight,
        optional_i64(sample.head_us, "head_us")?,
        optional_i64(sample.first_event_us, "first_event_us")?,
        optional_i64(sample.first_content_us, "first_content_us")?,
        optional_i64(sample.first_visible_us, "first_visible_us")?,
        optional_i64(sample.last_content_us, "last_content_us")?,
        to_i64(sample.done_us, "done_us")?,
        sample.content_events,
        to_i64(sample.thinking_bytes, "thinking_bytes")?,
        to_i64(sample.input, "input")?,
        to_i64(sample.cache_read, "cache_read")?,
        to_i64(sample.cache_write, "cache_write")?,
        to_i64(sample.output, "output")?,
        to_i64(sample.reasoning, "reasoning")?,
        optional_i64(sample.predicted_ttft_us, "predicted_ttft_us")?,
        optional_i64(sample.predicted_total_us, "predicted_total_us")?,
        optional_i64(sample.visible_bytes, "visible_bytes")?,
        sample.responses,
    ])?;
    connection
        .prepare_cached("DELETE FROM speed_samples WHERE recorded_at < ?1")?
        .execute([recorded - to_i64(MAX_SAMPLE_AGE.as_millis(), RECORDED)?])?;
    let stored: i64 = connection
        .prepare_cached(COUNT_SAMPLES)?
        .query_row([endpoint], |row| row.get(0))?;
    if from_i64(stored, "samples")? > MAX_SAMPLES_PER_ENDPOINT as u64 {
        thin_stored(connection, endpoint)?;
    }
    connection
        .prepare_cached(PRUNE_ENDPOINTS)?
        .execute([to_i64(MAX_ENDPOINTS, "endpoints")?])?;
    Ok(())
}

/// Thins `endpoint`'s stored samples as [`thinning`] plans.
fn thin_stored(connection: &Connection, endpoint: i64) -> Result<(), SessionError> {
    let mut ids = Vec::new();
    let mut shapes = Vec::new();
    let mut statement = connection.prepare_cached(SHAPES)?;
    let mut rows = statement.query([endpoint])?;
    while let Some(row) = rows.next()? {
        ids.push(row.get::<_, i64>("id")?);
        shapes.push(Shaped {
            recorded_at_ms: unsigned(row, RECORDED)?,
            cell: cell(
                &SampleOutcome::from_code(row.get(OUTCOME)?)?,
                row.get("flags")?,
                row.get("in_flight")?,
                unsigned(row, "thinking_bytes")?,
                [
                    unsigned(row, "input")?.saturating_add(unsigned(row, "cache_write")?),
                    unsigned(row, "cache_read")?,
                    unsigned(row, "output")?,
                    unsigned(row, "reasoning")?,
                ],
            ),
            responses: row.get("responses")?,
        });
    }
    for step in thinning(&shapes, THINNED_SAMPLES_PER_ENDPOINT) {
        let dropped = match step {
            Thin::Merge { from, into } => {
                connection
                    .prepare_cached(MERGE_SAMPLE)?
                    .execute([ids[from], ids[into]])?;
                from
            }
            Thin::Drop(index) => index,
        };
        connection
            .prepare_cached(DROP_SAMPLE)?
            .execute([ids[dropped]])?;
    }
    Ok(())
}

/// What thinning reads of a sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shaped {
    pub recorded_at_ms: u64,
    /// Samples of one cell are alike: same outcome, streaming and reasoning,
    /// as many requests in flight, and token counts within a factor of two.
    pub cell: u64,
    pub responses: u32,
}

impl Shaped {
    pub fn of(sample: &SpeedSample) -> Self {
        Self {
            recorded_at_ms: sample.recorded_at_ms,
            cell: cell(
                &sample.outcome,
                sample.flags,
                sample.in_flight,
                sample.thinking_bytes,
                [
                    sample.input.saturating_add(sample.cache_write),
                    sample.cache_read,
                    sample.output,
                    sample.reasoning,
                ],
            ),
            responses: sample.responses,
        }
    }
}

/// One step of thinning, by position in the thinned samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Thin {
    /// The sample at `from` goes, and the one at `into` stands for the
    /// responses of both.
    Merge { from: usize, into: usize },
    /// The sample goes with its responses.
    Drop(usize),
}

/// The steps, in order, that leave `target` of `samples`. Each merges the
/// two neighbours in time of the cell holding the most samples that stand
/// for the fewest responses together, the oldest pair first, so a crowded
/// cell's samples come to stand for a few responses each rather than one
/// for all. Once no cell holds two, the oldest samples go.
pub fn thinning(samples: &[Shaped], target: usize) -> Vec<Thin> {
    let mut order: Vec<usize> = (0..samples.len()).collect();
    order.sort_by_key(|&index| (samples[index].recorded_at_ms, index));
    let mut cells: HashMap<u64, Vec<usize>> = HashMap::new();
    for &index in &order {
        cells.entry(samples[index].cell).or_default().push(index);
    }
    let mut responses: Vec<u64> = samples
        .iter()
        .map(|sample| u64::from(sample.responses))
        .collect();
    let mut steps = Vec::new();
    let mut remaining = samples.len();
    while remaining > target {
        let crowded = cells
            .values_mut()
            .filter(|members| members.len() > 1)
            .max_by_key(|members| {
                let oldest = members[0];
                (
                    members.len(),
                    Reverse((samples[oldest].recorded_at_ms, oldest)),
                )
            });
        let Some(members) = crowded else {
            break;
        };
        let pair = (0..members.len() - 1)
            .min_by_key(|&at| responses[members[at]] + responses[members[at + 1]])
            .unwrap_or_default();
        let (from, into) = (members[pair], members[pair + 1]);
        responses[into] += responses[from];
        members.remove(pair);
        steps.push(Thin::Merge { from, into });
        remaining -= 1;
    }
    if remaining > target {
        let mut kept: Vec<usize> = cells.into_values().flatten().collect();
        kept.sort_by_key(|&index| (samples[index].recorded_at_ms, index));
        steps.extend(kept[..remaining - target].iter().copied().map(Thin::Drop));
    }
    steps
}

/// A cell's number: the outcome, whether the response streamed and how it
/// reasoned, the requests in flight up to [`MAX_CELL_IN_FLIGHT`], and the
/// binary order of magnitude of each token count.
fn cell(
    outcome: &SampleOutcome,
    flags: u32,
    in_flight: u32,
    thinking_bytes: u64,
    tokens: [u64; 4],
) -> u64 {
    let reasoned = u64::from(tokens[3] > 0) | u64::from(thinking_bytes > 0) << 1;
    let head = outcome.code().unsigned_abs() << 6
        | u64::from(flags & SAMPLE_UNSTREAMED != 0) << 5
        | reasoned << 3
        | u64::from(in_flight.min(MAX_CELL_IN_FLIGHT));
    tokens.iter().fold(head, |cell, count| {
        cell << MAGNITUDE_BITS | u64::from(count.saturating_add(1).ilog2())
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        EndpointKind, MAX_ENDPOINTS, MAX_SAMPLE_AGE, MAX_SAMPLES_PER_ENDPOINT,
        SAMPLE_PROMPT_PROGRESS, SAMPLE_RESENT, SAMPLE_UNSTREAMED, SampleOutcome, Shaped,
        SpeedEndpoint, SpeedSample, SpeedSamples, THINNED_SAMPLES_PER_ENDPOINT, Thin, insert,
        thinning,
    };
    use crate::StateDir;
    use crate::deferred::{self, DeferredRow};

    const PROVIDER: &str = "provider";
    const ORIGIN: &str = "local";
    const OTHER: &str = "remote";
    const MODEL: &str = "test-model";
    const START: u64 = 1234;
    const VISIBLE_BYTES: u64 = 40;
    const CROWDED: u64 = 1;
    const SPARSE: u64 = 2;

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_owned());
        (temp, dir)
    }

    fn sample() -> SpeedSample {
        SpeedSample {
            endpoint: SpeedEndpoint {
                kind: EndpointKind::Chat,
                provider: PROVIDER.into(),
                origin: ORIGIN.into(),
                tier: String::new(),
                model: MODEL.into(),
                fast: true,
            },
            recorded_at_ms: START,
            purpose: Some("agent".into()),
            effort: None,
            outcome: SampleOutcome::Completed,
            flags: SAMPLE_RESENT | SAMPLE_PROMPT_PROGRESS,
            in_flight: 1,
            head_us: None,
            first_event_us: Some(11),
            first_content_us: Some(12),
            first_visible_us: Some(13),
            last_content_us: Some(13),
            done_us: 14,
            content_events: 2,
            thinking_bytes: 32,
            input: 50,
            cache_read: 20,
            cache_write: 10,
            output: 9,
            reasoning: 3,
            predicted_ttft_us: Some(15),
            predicted_total_us: None,
            visible_bytes: Some(VISIBLE_BYTES),
            responses: 1,
        }
    }

    #[test_case(SampleOutcome::Completed; "completed")]
    #[test_case(SampleOutcome::Errored; "errored")]
    #[test_case(SampleOutcome::Cancelled; "cancelled")]
    fn deferred_samples_round_trip(outcome: SampleOutcome) {
        let (_temp, dir) = state();
        let sample = SpeedSample {
            outcome,
            ..sample()
        };
        deferred::hold(&dir, DeferredRow::SpeedSample(sample.clone()));
        deferred::flush(&dir).unwrap();
        let reader = SpeedSamples::open_read_only(&dir).unwrap().unwrap();
        let endpoints = reader.endpoints().unwrap();
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].samples, 1);
        assert_eq!(reader.newest(endpoints[0].id, 1).unwrap(), [sample]);
        assert!(reader.reset(endpoints[0].id, START).is_err());
    }

    #[test]
    fn chat_and_decision_samples_of_one_model_stay_apart() {
        let (_temp, dir) = state();
        let store = SpeedSamples::open(&dir).unwrap();
        let chat = sample();
        let mut decision = sample();
        decision.endpoint.kind = EndpointKind::Decision;
        decision.recorded_at_ms += 1;
        decision.flags = SAMPLE_UNSTREAMED;
        decision.in_flight = 3;
        store.append(&chat).unwrap();
        store.append(&decision).unwrap();
        let endpoints = store.endpoints().unwrap();
        assert_eq!(endpoints.len(), 2);
        for (stored, expected) in endpoints.iter().zip([decision, chat]) {
            assert_eq!(stored.endpoint, expected.endpoint);
            assert_eq!(store.newest(stored.id, 2).unwrap(), [expected]);
        }
    }

    #[test]
    fn read_only_missing_database_stays_absent() {
        let (temp, dir) = state();
        assert!(SpeedSamples::open_read_only(&dir).unwrap().is_none());
        assert_eq!(temp.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn past_the_cap_alike_samples_merge_and_keep_their_responses() {
        let (_temp, dir) = state();
        let store = SpeedSamples::open(&dir).unwrap();
        let mut sample = sample();
        let tx = store.database.connection().unchecked_transaction().unwrap();
        let cap = MAX_SAMPLES_PER_ENDPOINT as u64;
        for time in (0..=cap).rev() {
            sample.recorded_at_ms = time;
            insert(&tx, &sample).unwrap();
        }
        tx.commit().unwrap();
        let endpoint = &store.endpoints().unwrap()[0];
        assert_eq!((endpoint.samples, endpoint.last_used_ms), (cap + 1, cap));
        let kept = store.newest(endpoint.id, MAX_SAMPLES_PER_ENDPOINT).unwrap();
        assert_eq!(kept.len(), THINNED_SAMPLES_PER_ENDPOINT);
        assert_eq!(kept[0].recorded_at_ms, cap);
        let responses: u64 = kept.iter().map(|kept| u64::from(kept.responses)).sum();
        assert_eq!(responses, cap + 1);
    }

    fn shaped(cell: u64, responses: &[u32]) -> Vec<Shaped> {
        responses
            .iter()
            .enumerate()
            .map(|(at, responses)| Shaped {
                recorded_at_ms: at as u64,
                cell,
                responses: *responses,
            })
            .collect()
    }

    #[test]
    fn thinning_merges_the_fewest_responses_of_the_crowded_cell_first() {
        let mut samples = shaped(CROWDED, &[5, 1, 1, 5, 1]);
        samples.extend(shaped(SPARSE, &[1, 1]));

        assert_eq!(
            thinning(&samples, samples.len() - 2),
            [
                Thin::Merge { from: 1, into: 2 },
                Thin::Merge { from: 3, into: 4 }
            ]
        );
    }

    #[test]
    fn thinning_drops_the_oldest_once_no_cell_holds_two() {
        let newest_first: Vec<Shaped> = (0..3)
            .rev()
            .map(|at| Shaped {
                recorded_at_ms: at,
                cell: at,
                responses: 1,
            })
            .collect();

        assert_eq!(thinning(&newest_first, 1), [Thin::Drop(2), Thin::Drop(1)]);
    }

    #[test]
    fn age_cutoff_is_inclusive_and_reaches_idle_endpoints() {
        let (_temp, dir) = state();
        let store = SpeedSamples::open(&dir).unwrap();
        let mut sample = sample();
        store.append(&sample).unwrap();
        sample.recorded_at_ms += 1;
        store.append(&sample).unwrap();
        let boundary = sample.clone();
        sample.endpoint.origin = OTHER.into();
        sample.recorded_at_ms += MAX_SAMPLE_AGE.as_millis() as u64;
        store.append(&sample).unwrap();
        let endpoints = store.endpoints().unwrap();
        assert_eq!(
            store
                .newest(endpoints[1].id, MAX_SAMPLES_PER_ENDPOINT)
                .unwrap(),
            [boundary]
        );
    }

    #[test]
    fn endpoint_cap_evicts_least_recently_used_and_cascades() {
        let (_temp, dir) = state();
        let store = SpeedSamples::open(&dir).unwrap();
        let mut sample = sample();
        let tx = store.database.connection().unchecked_transaction().unwrap();
        for index in 0..MAX_ENDPOINTS {
            sample.endpoint.origin = index.to_string();
            sample.recorded_at_ms = START + index as u64;
            insert(&tx, &sample).unwrap();
        }
        tx.commit().unwrap();
        let before = store.endpoints().unwrap();
        let oldest = &before[MAX_ENDPOINTS - 1];
        let victim = &before[MAX_ENDPOINTS - 2];
        sample.endpoint = oldest.endpoint.clone();
        sample.recorded_at_ms += 1;
        store.append(&sample).unwrap();
        sample.endpoint.origin = OTHER.into();
        sample.recorded_at_ms += 1;
        store.append(&sample).unwrap();
        let after = store.endpoints().unwrap();
        assert_eq!(after.len(), MAX_ENDPOINTS);
        assert_eq!(after[0].endpoint, sample.endpoint);
        assert_eq!(after[1].id, oldest.id);
        assert!(!after.iter().any(|e| e.id == victim.id));
        let remaining: i64 = store
            .database
            .connection()
            .query_row(
                "SELECT count(*) FROM speed_samples WHERE endpoint = ?1",
                [victim.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test_case(|endpoint| endpoint.provider = OTHER.into(); "different_provider")]
    #[test_case(|endpoint| endpoint.origin = OTHER.into(); "different_origin")]
    #[test_case(|endpoint| endpoint.kind = EndpointKind::Decision; "different_kind")]
    fn resets_are_endpoint_scoped(change: fn(&mut SpeedEndpoint)) {
        let (_temp, dir) = state();
        let store = SpeedSamples::open(&dir).unwrap();
        let mut sample = sample();
        store.append(&sample).unwrap();
        let original = store.endpoints().unwrap()[0].id;
        change(&mut sample.endpoint);
        store.append(&sample).unwrap();
        assert!(store.reset(original, START).unwrap());
        assert!(!store.reset(original, START).unwrap());
        let endpoints = store.endpoints().unwrap();
        assert_eq!(endpoints.len(), 1);
        assert_eq!(store.newest(endpoints[0].id, 1).unwrap(), [sample]);
        assert_eq!(store.reset_all(START).unwrap(), 1);
        assert!(store.endpoints().unwrap().is_empty());
        assert_eq!(store.reset_all(START).unwrap(), 0);
    }

    #[test_case(false; "one_endpoint")]
    #[test_case(true; "every_endpoint")]
    fn a_stale_reset_never_reaches_an_endpoint_added_after_it(all: bool) {
        let (_temp, dir) = state();
        let store = SpeedSamples::open(&dir).unwrap();
        let mut sample = sample();
        store.append(&sample).unwrap();
        sample.endpoint.origin = OTHER.into();
        sample.recorded_at_ms += 1;
        store.append(&sample).unwrap();
        let newest = store.endpoints().unwrap()[0].id;
        if all {
            store.reset_all(sample.recorded_at_ms).unwrap();
        } else {
            assert!(store.reset(newest, sample.recorded_at_ms).unwrap());
        }
        sample.endpoint.provider = OTHER.into();
        sample.recorded_at_ms += 1;
        store.append(&sample).unwrap();
        let added = store.endpoints().unwrap()[0].id;

        assert_ne!(added, newest);
        assert!(!store.reset(newest, sample.recorded_at_ms).unwrap());
        assert_eq!(store.newest(added, 1).unwrap(), [sample]);
    }

    #[test_case(false; "one_endpoint")]
    #[test_case(true; "every_endpoint")]
    fn a_reset_keeps_held_samples_from_coming_back(all: bool) {
        let (_temp, dir) = state();
        let before = sample();
        let mut unstored = before.clone();
        unstored.endpoint.provider = OTHER.into();
        let mut after = before.clone();
        after.recorded_at_ms += 1;
        let store = SpeedSamples::open(&dir).unwrap();
        store.append(&before).unwrap();
        deferred::hold(&dir, DeferredRow::SpeedSample(before.clone()));
        deferred::hold(&dir, DeferredRow::SpeedSample(unstored));
        deferred::hold(&dir, DeferredRow::SpeedSample(after.clone()));
        let reset_at = before.recorded_at_ms;
        if all {
            store.reset_all(reset_at).unwrap();
        } else {
            store
                .reset(store.endpoints().unwrap()[0].id, reset_at)
                .unwrap();
        }

        deferred::flush(&dir).unwrap();

        let endpoints = store.endpoints().unwrap();
        let expected = if all { 1 } else { 2 };
        assert_eq!(endpoints.len(), expected);
        let survivor = endpoints
            .iter()
            .find(|stored| stored.endpoint == before.endpoint)
            .unwrap();
        assert_eq!(
            store.newest(survivor.id, MAX_SAMPLES_PER_ENDPOINT).unwrap(),
            [after]
        );
    }

    #[test]
    fn resets_are_read_in_order_of_generation() {
        let (_temp, dir) = state();
        let store = SpeedSamples::open(&dir).unwrap();
        let sample = sample();
        store.append(&sample).unwrap();
        let id = store.endpoints().unwrap()[0].id;
        assert!(store.resets_after(0).unwrap().is_empty());

        store.reset(id, START).unwrap();
        let one = store.resets_after(0).unwrap();
        assert_eq!(
            one.iter()
                .map(|reset| (reset.endpoint.as_ref(), reset.reset_at_ms))
                .collect::<Vec<_>>(),
            [(Some(&sample.endpoint), START)]
        );
        store.reset_all(START + 1).unwrap();
        let every = store.resets_after(one[0].generation).unwrap();
        assert_eq!(every.len(), 1);
        assert!(every[0].generation > one[0].generation);
        assert_eq!(
            (&every[0].endpoint, every[0].reset_at_ms),
            (&None, START + 1)
        );
        assert!(store.resets_after(every[0].generation).unwrap().is_empty());
    }
}
