//! What each turn spent and how it ended, and the tasks assembled from those
//! turns, behind the Usage page's Efficiency view.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use rusqlite::{Connection, Params, Row, Rows, params};
use serde::{Deserialize, Serialize};

use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::{ID_BYTES, MessageId, SessionId};
use crate::sessions::{RuntimeRetry, SessionDatabase, SessionError, from_i64, to_i64};
use crate::{StateClass, StateDir, StorageError};

pub const MAX_TURNS: usize = 100_000;
pub const MAX_AGE: Duration = Duration::from_secs(365 * 24 * 60 * 60);
/// Turns recorded between two checks for turns past [`MAX_TURNS`].
const SURPLUS_PRUNE_EVERY: i64 = 256;
/// The label a turn that wrote files carries from the moment it is stored.
pub const FILES_WRITTEN: &str = "files_written";
pub const YES: &str = "yes";
pub const NO: &str = "no";
const CERTAIN: f64 = 1.0;
const APPEND: &str = "efficiency turn append";
const JUDGE: &str = "efficiency turn judgement";
const SETTLE: &str = "efficiency task settle";
const MAIN_INVOCATION: &str = "";
const TURN_COLUMNS: &str = "id, session_id, prompt_id, invocation_id, parent_prompt, started_at, \
    ended_at, cwd, origin, end_reason, tool_calls, tool_errors, rewound_at, judged_at";
const DROP_TURN: &str = "DELETE FROM efficiency_turns WHERE session_id = ?1 AND prompt_id = ?2 \
    AND invocation_id = ?3 AND settled_at IS NULL";
const SETTLED_SAME_TURN: &str = "SELECT 1 FROM efficiency_turns WHERE session_id = ?1 \
    AND prompt_id = ?2 AND invocation_id = ?3 AND settled_at IS NOT NULL";
const INSERT_TURN: &str = "INSERT INTO efficiency_turns (session_id, prompt_id, invocation_id, \
    parent_prompt, started_at, ended_at, cwd, origin, end_reason, tool_calls, tool_errors) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) RETURNING id";
const INSERT_MODEL: &str = "INSERT INTO efficiency_turn_models (turn, purpose, provider, model, \
    effort, subscription, steps, input, cache_read, cache_write, output, reasoning, cost, unpriced, \
    reasoning_estimated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)";
const MODELS_OF: &str = "SELECT purpose, provider, model, effort, subscription, steps, input, \
    cache_read, cache_write, output, reasoning, cost, unpriced, reasoning_estimated \
    FROM efficiency_turn_models \
    WHERE turn = ?1 ORDER BY purpose, provider, model, effort, subscription";
const LABELS_OF: &str =
    "SELECT question, label, probability FROM efficiency_labels WHERE turn = ?1 ORDER BY question";
const TASK_LABELS: &str = "SELECT l.question, l.label, l.probability FROM efficiency_labels l \
    JOIN efficiency_turns t ON t.id = l.turn WHERE t.task = ?1 ORDER BY t.id, l.question";
const INSERT_LABEL: &str = "INSERT OR REPLACE INTO efficiency_labels (turn, question, label, \
    probability) VALUES (?1, ?2, ?3, ?4)";
const MARK_JUDGED: &str = "UPDATE efficiency_turns SET judged_at = ?2, judge_cost = ?3, \
    judge_tokens = ?4 WHERE id = ?1";
const MARK_REWOUND: &str = "UPDATE efficiency_turns SET rewound_at = coalesce(rewound_at, ?3) \
    WHERE session_id = ?1 AND ((prompt_id = ?2 AND invocation_id = '') OR parent_prompt = ?2)";
const ABANDON_REWOUND: &str = "UPDATE efficiency_tasks SET outcome = ?3, outcome_source = ?4, \
    uncertain = 0 WHERE id IN (SELECT task FROM efficiency_turns WHERE session_id = ?1 \
    AND ((prompt_id = ?2 AND invocation_id = '') OR parent_prompt = ?2) AND task IS NOT NULL)";
const UNSETTLED_TURN: &str = "SELECT 1 FROM efficiency_turns WHERE id = ?1 AND settled_at IS NULL";
const SETTLE_TURN: &str = "UPDATE efficiency_turns SET settled_at = ?2, task = ?3 WHERE id = ?1";
const INSERT_TASK: &str = "INSERT INTO efficiency_tasks (session_id, kind, started_at, closed_at, \
    close_reason, outcome, outcome_source, confirmed, uncertain, turns, corrections, provider, \
    model, effort, mixed, task_type, size, cwd, steps, tool_calls, tool_errors, input, cache_read, \
    cache_write, output, reasoning, cost, unpriced, subscription, subagent_cost, compaction_cost, \
    duration_ms, reasoning_estimated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, \
    ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, \
    ?32, ?33) RETURNING id";
const TASKS_IN: &str = "SELECT * FROM efficiency_tasks WHERE closed_at >= ?1 AND closed_at < ?2 \
    AND (?3 IS NULL OR kind = ?3) ORDER BY closed_at DESC, id DESC";
const AWAITING_JUDGE: &str = "SELECT count(*) FROM efficiency_turns WHERE settled_at IS NULL \
    AND judged_at IS NULL AND rewound_at IS NULL AND origin != ?1 \
    AND (invocation_id = '' OR origin = ?2)";
const JUDGE_SPEND: &str = "SELECT count(*), coalesce(sum(judge_cost), 0), \
    coalesce(sum(judge_tokens), 0), count(*) - count(judge_cost) FROM efficiency_turns \
    WHERE judged_at >= ?1 AND judged_at < ?2";
const PRUNE_AGED_TURNS: &str = "DELETE FROM efficiency_turns WHERE ended_at < ?1";
const PRUNE_AGED_TASKS: &str = "DELETE FROM efficiency_tasks WHERE closed_at < ?1";
const PRUNE_SURPLUS_TURNS: &str = "DELETE FROM efficiency_turns WHERE id IN (SELECT id FROM \
    efficiency_turns ORDER BY id DESC LIMIT -1 OFFSET ?1)";

pub(crate) const TABLES: &str = r#"
CREATE TABLE efficiency_tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id BLOB NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('main', 'subagent')),
    started_at INTEGER NOT NULL CHECK(started_at >= 0),
    closed_at INTEGER NOT NULL CHECK(closed_at >= started_at),
    close_reason TEXT NOT NULL CHECK(close_reason IN ('new_request', 'quiet', 'run_ended')),
    outcome TEXT NOT NULL CHECK(outcome IN ('succeeded', 'abandoned')),
    outcome_source TEXT NOT NULL CHECK(outcome_source IN ('signal', 'judge', 'assumed')),
    confirmed INTEGER NOT NULL CHECK(confirmed IN (0, 1)),
    uncertain INTEGER NOT NULL CHECK(uncertain IN (0, 1)),
    turns INTEGER NOT NULL CHECK(turns >= 1),
    corrections INTEGER NOT NULL CHECK(corrections >= 0),
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    mixed INTEGER NOT NULL CHECK(mixed IN (0, 1)),
    task_type TEXT CHECK(task_type IN ('bug_fix', 'feature', 'refactor', 'question', 'research',
        'review', 'ops')),
    size INTEGER CHECK(size BETWEEN 1 AND 5),
    cwd TEXT NOT NULL,
    steps INTEGER NOT NULL CHECK(steps >= 0),
    tool_calls INTEGER NOT NULL CHECK(tool_calls >= 0),
    tool_errors INTEGER NOT NULL CHECK(tool_errors >= 0),
    input INTEGER NOT NULL CHECK(input >= 0),
    cache_read INTEGER NOT NULL CHECK(cache_read >= 0),
    cache_write INTEGER NOT NULL CHECK(cache_write >= 0),
    output INTEGER NOT NULL CHECK(output >= 0),
    reasoning INTEGER NOT NULL CHECK(reasoning >= 0),
    cost REAL NOT NULL CHECK(cost >= 0),
    unpriced INTEGER NOT NULL CHECK(unpriced >= 0),
    subscription INTEGER NOT NULL CHECK(subscription IN (0, 1)),
    subagent_cost REAL NOT NULL CHECK(subagent_cost >= 0),
    compaction_cost REAL NOT NULL CHECK(compaction_cost >= 0),
    duration_ms INTEGER NOT NULL CHECK(duration_ms >= 0)
) STRICT;
CREATE INDEX efficiency_tasks_recency ON efficiency_tasks(closed_at);
CREATE TABLE efficiency_turns (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id BLOB NOT NULL,
    prompt_id BLOB NOT NULL,
    invocation_id TEXT NOT NULL DEFAULT '',
    parent_prompt BLOB,
    started_at INTEGER NOT NULL CHECK(started_at >= 0),
    ended_at INTEGER NOT NULL CHECK(ended_at >= started_at),
    cwd TEXT NOT NULL,
    origin TEXT NOT NULL CHECK(origin IN ('user', 'steer', 'automatic')),
    end_reason TEXT NOT NULL CHECK(end_reason IN ('finished', 'max_tokens', 'max_steps',
        'cancelled', 'refusal', 'error', 'steered', 'failed')),
    tool_calls INTEGER NOT NULL CHECK(tool_calls >= 0),
    tool_errors INTEGER NOT NULL CHECK(tool_errors >= 0),
    rewound_at INTEGER CHECK(rewound_at >= 0),
    judged_at INTEGER CHECK(judged_at >= 0),
    judge_cost REAL CHECK(judge_cost >= 0),
    judge_tokens INTEGER NOT NULL DEFAULT 0 CHECK(judge_tokens >= 0),
    settled_at INTEGER CHECK(settled_at >= 0),
    task INTEGER REFERENCES efficiency_tasks(id) ON DELETE CASCADE,
    UNIQUE(session_id, prompt_id, invocation_id)
) STRICT;
CREATE INDEX efficiency_turns_age ON efficiency_turns(ended_at);
CREATE INDEX efficiency_turns_unsettled ON efficiency_turns(session_id, ended_at)
    WHERE settled_at IS NULL;
CREATE INDEX efficiency_turns_children ON efficiency_turns(session_id, parent_prompt)
    WHERE parent_prompt IS NOT NULL;
CREATE INDEX efficiency_turns_task ON efficiency_turns(task) WHERE task IS NOT NULL;
CREATE INDEX efficiency_turns_judged ON efficiency_turns(judged_at) WHERE judged_at IS NOT NULL;
CREATE TABLE efficiency_turn_models (
    turn INTEGER NOT NULL REFERENCES efficiency_turns(id) ON DELETE CASCADE,
    purpose TEXT NOT NULL CHECK(purpose IN ('chat', 'compaction')),
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    subscription INTEGER NOT NULL CHECK(subscription IN (0, 1)),
    steps INTEGER NOT NULL CHECK(steps >= 1),
    input INTEGER NOT NULL CHECK(input >= 0),
    cache_read INTEGER NOT NULL CHECK(cache_read >= 0),
    cache_write INTEGER NOT NULL CHECK(cache_write >= 0),
    output INTEGER NOT NULL CHECK(output >= 0),
    reasoning INTEGER NOT NULL CHECK(reasoning >= 0),
    cost REAL NOT NULL CHECK(cost >= 0),
    unpriced INTEGER NOT NULL CHECK(unpriced >= 0),
    PRIMARY KEY(turn, purpose, provider, model, effort, subscription)
) STRICT, WITHOUT ROWID;
CREATE TABLE efficiency_labels (
    turn INTEGER NOT NULL REFERENCES efficiency_turns(id) ON DELETE CASCADE,
    question TEXT NOT NULL,
    label TEXT NOT NULL,
    probability REAL NOT NULL CHECK(probability >= 0 AND probability <= 1),
    PRIMARY KEY(turn, question)
) STRICT, WITHOUT ROWID;
"#;
/// Schema 86. `NULL` marks a row stored before Caudra estimated reasoning a
/// provider leaves out of its usage.
pub(crate) const REASONING_ESTIMATED: &str = "
ALTER TABLE efficiency_turn_models ADD COLUMN reasoning_estimated INTEGER
    CHECK(reasoning_estimated IN (0, 1));
ALTER TABLE efficiency_tasks ADD COLUMN reasoning_estimated INTEGER
    CHECK(reasoning_estimated IN (0, 1));
";

text_enum! {
    TurnOrigin as "efficiency turn origin" {
        User = "user",
        Steer = "steer",
        Automatic = "automatic",
    }
}

text_enum! {
    TurnEnd as "efficiency turn end" {
        Finished = "finished",
        MaxTokens = "max_tokens",
        MaxSteps = "max_steps",
        Cancelled = "cancelled",
        Refusal = "refusal",
        Error = "error",
        Steered = "steered",
        Failed = "failed",
    }
}

text_enum! {
    UsagePurpose as "efficiency usage purpose" {
        Chat = "chat",
        Compaction = "compaction",
    }
}

text_enum! {
    TaskKind as "efficiency task kind" {
        Main = "main",
        Subagent = "subagent",
    }
}

text_enum! {
    CloseReason as "efficiency task close reason" {
        NewRequest = "new_request",
        Quiet = "quiet",
        RunEnded = "run_ended",
    }
}

text_enum! {
    TaskOutcome as "efficiency task outcome" {
        Succeeded = "succeeded",
        Abandoned = "abandoned",
    }
}

text_enum! {
    OutcomeSource as "efficiency outcome source" {
        Signal = "signal",
        Judge = "judge",
        Assumed = "assumed",
    }
}

text_enum! {
    TaskType as "efficiency task type" {
        BugFix = "bug_fix",
        Feature = "feature",
        Refactor = "refactor",
        Question = "question",
        Research = "research",
        Review = "review",
        Ops = "ops",
    }
}

/// What one model spent on one turn, for one purpose, effort and billing.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelUse {
    pub purpose: UsagePurpose,
    pub provider: String,
    pub model: String,
    /// Empty when the requests named no effort.
    pub effort: String,
    pub subscription: bool,
    pub steps: u32,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
    /// Part of `reasoning` was estimated as the output past the visible
    /// text and tool calls, the provider counting reasoning only as output.
    /// `None` for a row stored before Caudra estimated it, whose `reasoning`
    /// of 0 says nothing.
    pub reasoning_estimated: Option<bool>,
    /// The cost of the requests that had one.
    pub cost: f64,
    /// Requests with no known cost.
    pub unpriced: u32,
}

/// A turn of the main conversation, or of one subagent run when
/// `invocation_id` is set.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnRecord {
    pub session_id: SessionId,
    pub prompt_id: MessageId,
    pub invocation_id: Option<String>,
    /// The main conversation's prompt that was open when a subagent turn
    /// began.
    pub parent_prompt: Option<MessageId>,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    pub cwd: String,
    pub origin: TurnOrigin,
    pub end: TurnEnd,
    pub tool_calls: u32,
    pub tool_errors: u32,
    /// It called a tool that writes files.
    pub wrote_files: bool,
    pub models: Vec<ModelUse>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Label {
    pub question: String,
    pub label: String,
    pub probability: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredTurn {
    pub id: i64,
    pub record: TurnRecord,
    pub rewound_at_ms: Option<u64>,
    pub judged_at_ms: Option<u64>,
    pub labels: Vec<Label>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskRecord {
    pub session_id: SessionId,
    pub kind: TaskKind,
    pub started_at_ms: u64,
    pub closed_at_ms: u64,
    pub close_reason: CloseReason,
    pub outcome: TaskOutcome,
    pub outcome_source: OutcomeSource,
    /// The next prompt asked something new or accepted the work, rather than
    /// the session going quiet.
    pub confirmed: bool,
    /// Some label the outcome rests on fell below the judge's confidence bar.
    pub uncertain: bool,
    pub turns: u32,
    pub corrections: u32,
    pub provider: String,
    pub model: String,
    pub effort: String,
    /// No one model wrote most of the task's output.
    pub mixed: bool,
    pub task_type: Option<TaskType>,
    pub size: Option<u8>,
    pub cwd: String,
    pub steps: u32,
    pub tool_calls: u32,
    pub tool_errors: u32,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
    /// Part of `reasoning` was estimated as the output past the visible
    /// text and tool calls, the provider counting reasoning only as output.
    /// `None` for a row stored before Caudra estimated it, whose `reasoning`
    /// of 0 says nothing.
    pub reasoning_estimated: Option<bool>,
    /// Every priced request, subagent runs and compaction included.
    pub cost: f64,
    pub unpriced: u32,
    pub subscription: bool,
    pub subagent_cost: f64,
    pub compaction_cost: f64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredTask {
    pub id: i64,
    #[serde(flatten)]
    pub task: TaskRecord,
}

/// Tasks closed from `from_ms` up to, not including, `to_ms`, of one kind or
/// any.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRange {
    pub from_ms: u64,
    pub to_ms: u64,
    pub kind: Option<TaskKind>,
}

/// What the judge spent since some moment.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct JudgeSpend {
    pub turns: u64,
    pub cost: f64,
    pub tokens: u64,
    pub unpriced: u64,
}

/// Where unsettled turns go: into a task, or into none.
#[derive(Debug, Clone, PartialEq)]
pub enum Settlement {
    Task {
        task: Box<TaskRecord>,
        turns: Vec<i64>,
    },
    Skip {
        turns: Vec<i64>,
    },
}

pub struct Efficiency {
    database: SessionDatabase,
}

impl Efficiency {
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

    pub fn append(&self, turn: &TurnRecord) -> Result<(), SessionError> {
        self.database
            .runtime_transaction(&RuntimeRetry::new(None, &|| false), APPEND, None, |tx| {
                insert(tx, turn)
            })
    }

    /// Turns no task took and none skipped yet, each session's in order.
    pub fn unsettled(&self) -> Result<Vec<StoredTurn>, SessionError> {
        self.turns_where("settled_at IS NULL ORDER BY session_id, ended_at, id", [])
    }

    /// The same for `session` alone.
    pub fn unsettled_in(&self, session: SessionId) -> Result<Vec<StoredTurn>, SessionError> {
        self.turns_where(
            "session_id = ?1 AND settled_at IS NULL ORDER BY ended_at, id",
            [session.as_bytes().as_slice()],
        )
    }

    /// The subagent turns begun while `prompt` was open in `session`.
    pub fn children(
        &self,
        session: SessionId,
        prompt: MessageId,
    ) -> Result<Vec<StoredTurn>, SessionError> {
        self.turns_where(
            "session_id = ?1 AND parent_prompt = ?2 ORDER BY ended_at, id",
            params![session.as_bytes().as_slice(), prompt.as_bytes().as_slice()],
        )
    }

    /// Stores the judge's labels for a turn, or none when it could not judge
    /// it, so the turn is never sent again.
    pub fn record_judgement(
        &self,
        turn: i64,
        labels: &[Label],
        cost: Option<f64>,
        tokens: u64,
        at_ms: u64,
    ) -> Result<(), SessionError> {
        self.database
            .runtime_transaction(&RuntimeRetry::new(None, &|| false), JUDGE, None, |tx| {
                let mut insert = tx.prepare_cached(INSERT_LABEL)?;
                for label in labels {
                    insert.execute(params![
                        turn,
                        label.question,
                        label.label,
                        label.probability
                    ])?;
                }
                tx.prepare_cached(MARK_JUDGED)?.execute(params![
                    turn,
                    to_i64(at_ms, "judged_at")?,
                    cost,
                    to_i64(tokens, "judge_tokens")?
                ])?;
                Ok(())
            })
    }

    /// Settles turns at `at_ms` in one transaction, returning the ids of the
    /// tasks stored. A settlement with a turn already settled, by another
    /// process, is skipped whole.
    pub fn settle(&self, settlements: &[Settlement], at_ms: u64) -> Result<Vec<i64>, SessionError> {
        let at = to_i64(at_ms, "settled_at")?;
        self.database
            .runtime_transaction(&RuntimeRetry::new(None, &|| false), SETTLE, None, |tx| {
                let mut tasks = Vec::new();
                let mut settle = tx.prepare_cached(SETTLE_TURN)?;
                let mut unsettled = tx.prepare_cached(UNSETTLED_TURN)?;
                for settlement in settlements {
                    let (Settlement::Task { turns, .. } | Settlement::Skip { turns }) = settlement;
                    let mut open = true;
                    for turn in turns {
                        open &= unsettled.exists([turn])?;
                    }
                    if !open {
                        continue;
                    }
                    let (task, turns) = match settlement {
                        Settlement::Task { task, turns } => (Some(insert_task(tx, task)?), turns),
                        Settlement::Skip { turns } => (None, turns),
                    };
                    tasks.extend(task);
                    for turn in turns {
                        settle.execute(params![turn, at, task])?;
                    }
                }
                Ok(tasks)
            })
    }

    /// Up to `limit` tasks of `range` that `keep` accepts, newest first.
    pub fn tasks(
        &self,
        range: &TaskRange,
        limit: usize,
        mut keep: impl FnMut(&TaskRecord) -> bool,
    ) -> Result<Vec<StoredTask>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(TASKS_IN)?;
        let mut rows = statement.query(params![
            to_i64(range.from_ms, "closed_at")?,
            to_i64(range.to_ms, "closed_at")?,
            range.kind.map(TaskKind::as_str),
        ])?;
        let mut tasks = Vec::new();
        while tasks.len() < limit
            && let Some(row) = rows.next()?
        {
            let task = task_of(row)?;
            if keep(&task.task) {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }

    /// Turns still waiting for the judge: a person's turns, and a subagent
    /// run's first.
    pub fn awaiting_judge(&self) -> Result<u64, SessionError> {
        let count = self
            .database
            .connection()
            .prepare_cached(AWAITING_JUDGE)?
            .query_row(
                [TurnOrigin::Automatic.as_str(), TurnOrigin::User.as_str()],
                |row| row.get(0),
            )?;
        from_i64(count, "turns")
    }

    /// What the judge spent on the turns it judged from `from_ms` until
    /// `to_ms`.
    pub fn judge_spend(&self, from_ms: u64, to_ms: u64) -> Result<JudgeSpend, SessionError> {
        let connection = self.database.connection();
        let mut statement = connection.prepare_cached(JUDGE_SPEND)?;
        let mut rows =
            statement.query([to_i64(from_ms, "judged_at")?, to_i64(to_ms, "judged_at")?])?;
        let Some(row) = rows.next()? else {
            return Ok(JudgeSpend::default());
        };
        Ok(JudgeSpend {
            turns: unsigned(row, 0, "turns")?,
            cost: row.get(1)?,
            tokens: unsigned(row, 2, "judge_tokens")?,
            unpriced: unsigned(row, 3, "unpriced")?,
        })
    }

    /// The labels of every turn of `task`, oldest turn first, the
    /// [`FILES_WRITTEN`] ones included.
    pub fn task_labels(&self, task: i64) -> Result<Vec<Label>, SessionError> {
        let connection = self.database.connection();
        labels(connection.prepare_cached(TASK_LABELS)?.query([task])?)
    }

    fn turns_where(
        &self,
        filter: &str,
        values: impl Params,
    ) -> Result<Vec<StoredTurn>, SessionError> {
        let connection = self.database.connection();
        let mut statement = connection.prepare(&format!(
            "SELECT {TURN_COLUMNS} FROM efficiency_turns WHERE {filter}"
        ))?;
        let mut rows = statement.query(values)?;
        let mut turns = Vec::new();
        while let Some(row) = rows.next()? {
            turns.push(turn_of(connection, row)?);
        }
        Ok(turns)
    }
}

pub(crate) fn insert(connection: &Connection, turn: &TurnRecord) -> Result<(), SessionError> {
    let session = turn.session_id.as_bytes().as_slice();
    let prompt = turn.prompt_id.as_bytes().as_slice();
    let invocation = turn.invocation_id.as_deref().unwrap_or(MAIN_INVOCATION);
    let ended = to_i64(turn.ended_at_ms, "ended_at")?;
    connection
        .prepare_cached(DROP_TURN)?
        .execute(params![session, prompt, invocation])?;
    if connection
        .prepare_cached(SETTLED_SAME_TURN)?
        .exists(params![session, prompt, invocation])?
    {
        return Ok(());
    }
    let id: i64 = connection.prepare_cached(INSERT_TURN)?.query_row(
        params![
            session,
            prompt,
            invocation,
            turn.parent_prompt
                .as_ref()
                .map(|parent| parent.as_bytes().as_slice()),
            to_i64(turn.started_at_ms, "started_at")?,
            ended,
            turn.cwd,
            turn.origin.as_str(),
            turn.end.as_str(),
            turn.tool_calls,
            turn.tool_errors,
        ],
        |row| row.get(0),
    )?;
    if turn.wrote_files {
        connection.prepare_cached(INSERT_LABEL)?.execute(params![
            id,
            FILES_WRITTEN,
            YES,
            CERTAIN
        ])?;
    }
    let mut insert_model = connection.prepare_cached(INSERT_MODEL)?;
    for model in &turn.models {
        insert_model.execute(params![
            id,
            model.purpose.as_str(),
            model.provider,
            model.model,
            model.effort,
            model.subscription,
            model.steps,
            to_i64(model.input, "input")?,
            to_i64(model.cache_read, "cache_read")?,
            to_i64(model.cache_write, "cache_write")?,
            to_i64(model.output, "output")?,
            to_i64(model.reasoning, "reasoning")?,
            model.cost,
            model.unpriced,
            model.reasoning_estimated,
        ])?;
    }
    let oldest = ended - to_i64(MAX_AGE.as_millis(), "ended_at")?;
    connection
        .prepare_cached(PRUNE_AGED_TURNS)?
        .execute([oldest])?;
    connection
        .prepare_cached(PRUNE_AGED_TASKS)?
        .execute([oldest])?;
    if id % SURPLUS_PRUNE_EVERY == 0 {
        connection
            .prepare_cached(PRUNE_SURPLUS_TURNS)?
            .execute([to_i64(MAX_TURNS, "turns")?])?;
    }
    Ok(())
}

/// Marks the main turns of `prompts`, and the subagent turns begun under
/// them, as rewound, once a rewrite dropped their items.
pub(crate) fn mark_rewound<'a>(
    connection: &Connection,
    session: SessionId,
    prompts: impl IntoIterator<Item = &'a MessageId>,
    at_ms: u64,
) -> Result<(), SessionError> {
    let at = to_i64(at_ms, "rewound_at")?;
    let session = session.as_bytes();
    let mut mark = connection.prepare_cached(MARK_REWOUND)?;
    let mut abandon = connection.prepare_cached(ABANDON_REWOUND)?;
    for prompt in prompts {
        let prompt = prompt.as_bytes().as_slice();
        mark.execute(params![session.as_slice(), prompt, at])?;
        abandon.execute(params![
            session.as_slice(),
            prompt,
            TaskOutcome::Abandoned.as_str(),
            OutcomeSource::Signal.as_str()
        ])?;
    }
    Ok(())
}

fn insert_task(connection: &Connection, task: &TaskRecord) -> Result<i64, SessionError> {
    Ok(connection.prepare_cached(INSERT_TASK)?.query_row(
        params![
            task.session_id.as_bytes().as_slice(),
            task.kind.as_str(),
            to_i64(task.started_at_ms, "started_at")?,
            to_i64(task.closed_at_ms, "closed_at")?,
            task.close_reason.as_str(),
            task.outcome.as_str(),
            task.outcome_source.as_str(),
            task.confirmed,
            task.uncertain,
            task.turns,
            task.corrections,
            task.provider,
            task.model,
            task.effort,
            task.mixed,
            task.task_type.map(TaskType::as_str),
            task.size,
            task.cwd,
            task.steps,
            task.tool_calls,
            task.tool_errors,
            to_i64(task.input, "input")?,
            to_i64(task.cache_read, "cache_read")?,
            to_i64(task.cache_write, "cache_write")?,
            to_i64(task.output, "output")?,
            to_i64(task.reasoning, "reasoning")?,
            task.cost,
            task.unpriced,
            task.subscription,
            task.subagent_cost,
            task.compaction_cost,
            to_i64(task.duration_ms, "duration_ms")?,
            task.reasoning_estimated,
        ],
        |row| row.get(0),
    )?)
}

fn turn_of(connection: &Connection, row: &Row<'_>) -> Result<StoredTurn, SessionError> {
    let id: i64 = row.get("id")?;
    let invocation: String = row.get("invocation_id")?;
    let mut models = Vec::new();
    let mut statement = connection.prepare_cached(MODELS_OF)?;
    let mut model_rows = statement.query([id])?;
    while let Some(model) = model_rows.next()? {
        models.push(ModelUse {
            purpose: parse_column(model, 0, "purpose")?,
            provider: model.get(1)?,
            model: model.get(2)?,
            effort: model.get(3)?,
            subscription: model.get(4)?,
            steps: model.get(5)?,
            input: unsigned(model, 6, "input")?,
            cache_read: unsigned(model, 7, "cache_read")?,
            cache_write: unsigned(model, 8, "cache_write")?,
            output: unsigned(model, 9, "output")?,
            reasoning: unsigned(model, 10, "reasoning")?,
            reasoning_estimated: model.get(13)?,
            cost: model.get(11)?,
            unpriced: model.get(12)?,
        });
    }
    let (written, labels): (Vec<Label>, Vec<Label>) =
        labels(connection.prepare_cached(LABELS_OF)?.query([id])?)?
            .into_iter()
            .partition(|label| label.question == FILES_WRITTEN);
    Ok(StoredTurn {
        id,
        record: TurnRecord {
            session_id: SessionId::from_bytes(id_bytes(row, "session_id")?),
            prompt_id: MessageId::from_bytes(id_bytes(row, "prompt_id")?),
            invocation_id: (invocation != MAIN_INVOCATION).then_some(invocation),
            parent_prompt: match row.get::<_, Option<Vec<u8>>>("parent_prompt")? {
                Some(bytes) => Some(MessageId::from_bytes(id_array(bytes, "parent_prompt")?)),
                None => None,
            },
            started_at_ms: unsigned(row, 5, "started_at")?,
            ended_at_ms: unsigned(row, 6, "ended_at")?,
            cwd: row.get("cwd")?,
            origin: parse_column(row, 8, "origin")?,
            end: parse_column(row, 9, "end_reason")?,
            tool_calls: row.get("tool_calls")?,
            tool_errors: row.get("tool_errors")?,
            wrote_files: !written.is_empty(),
            models,
        },
        rewound_at_ms: optional_unsigned(row, 12, "rewound_at")?,
        judged_at_ms: optional_unsigned(row, 13, "judged_at")?,
        labels,
    })
}

fn labels(mut rows: Rows<'_>) -> Result<Vec<Label>, SessionError> {
    let mut labels = Vec::new();
    while let Some(label) = rows.next()? {
        labels.push(Label {
            question: label.get(0)?,
            label: label.get(1)?,
            probability: label.get(2)?,
        });
    }
    Ok(labels)
}

fn task_of(row: &Row<'_>) -> Result<StoredTask, SessionError> {
    Ok(StoredTask {
        id: row.get("id")?,
        task: TaskRecord {
            session_id: SessionId::from_bytes(id_bytes(row, "session_id")?),
            kind: parse_column(row, 2, "kind")?,
            started_at_ms: unsigned(row, 3, "started_at")?,
            closed_at_ms: unsigned(row, 4, "closed_at")?,
            close_reason: parse_column(row, 5, "close_reason")?,
            outcome: parse_column(row, 6, "outcome")?,
            outcome_source: parse_column(row, 7, "outcome_source")?,
            confirmed: row.get("confirmed")?,
            uncertain: row.get("uncertain")?,
            turns: row.get("turns")?,
            corrections: row.get("corrections")?,
            provider: row.get("provider")?,
            model: row.get("model")?,
            effort: row.get("effort")?,
            mixed: row.get("mixed")?,
            task_type: match row.get::<_, Option<String>>("task_type")? {
                Some(_) => Some(parse_column(row, 16, "task_type")?),
                None => None,
            },
            size: row.get("size")?,
            cwd: row.get("cwd")?,
            steps: row.get("steps")?,
            tool_calls: row.get("tool_calls")?,
            tool_errors: row.get("tool_errors")?,
            input: unsigned(row, 22, "input")?,
            cache_read: unsigned(row, 23, "cache_read")?,
            cache_write: unsigned(row, 24, "cache_write")?,
            output: unsigned(row, 25, "output")?,
            reasoning: unsigned(row, 26, "reasoning")?,
            reasoning_estimated: row.get("reasoning_estimated")?,
            cost: row.get("cost")?,
            unpriced: row.get("unpriced")?,
            subscription: row.get("subscription")?,
            subagent_cost: row.get("subagent_cost")?,
            compaction_cost: row.get("compaction_cost")?,
            duration_ms: unsigned(row, 32, "duration_ms")?,
        },
    })
}

fn unsigned(row: &Row<'_>, index: usize, field: &'static str) -> Result<u64, SessionError> {
    from_i64(row.get(index)?, field)
}

fn optional_unsigned(
    row: &Row<'_>,
    index: usize,
    field: &'static str,
) -> Result<Option<u64>, SessionError> {
    row.get::<_, Option<i64>>(index)?
        .map(|value| from_i64(value, field))
        .transpose()
}

fn id_bytes(row: &Row<'_>, field: &'static str) -> Result<[u8; ID_BYTES], SessionError> {
    id_array(row.get(field)?, field)
}

fn id_array(bytes: Vec<u8>, field: &'static str) -> Result<[u8; ID_BYTES], SessionError> {
    bytes
        .try_into()
        .map_err(|bytes: Vec<u8>| SessionError::CorruptDatabaseValue {
            field,
            reason: format!("{} bytes", bytes.len()),
        })
}

#[cfg(test)]
mod tests {
    use std::slice;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        CERTAIN, CloseReason, Efficiency, FILES_WRITTEN, Label, MAX_AGE, ModelUse, NO,
        OutcomeSource, Settlement, StoredTask, StoredTurn, TaskKind, TaskOutcome, TaskRange,
        TaskRecord, TaskType, TurnEnd, TurnOrigin, TurnRecord, UsagePurpose, YES, mark_rewound,
    };
    use crate::StateDir;
    use crate::deferred::{self, DeferredRow};
    use crate::id::{MessageId, SessionId};

    const PROVIDER: &str = "anthropic";
    const MODEL: &str = "claude";
    const OTHER_MODEL: &str = "haiku";
    const EFFORT: &str = "high";
    const CWD: &str = "/work";
    const OTHER_CWD: &str = "/elsewhere";
    const START: u64 = 1_000_000;
    const TURN_MS: u64 = 5_000;
    const COST: f64 = 0.25;
    const JUDGE_COST: f64 = 0.001;
    const JUDGE_TOKENS: u64 = 900;
    const PROBABILITY: f64 = 0.9;
    const NEXT_PROMPT: &str = "next_prompt";
    const CORRECTION: &str = "correction";
    const INVOCATION: &str = "task-1";
    const ALL_TASKS: usize = 100;
    const END_MS: u64 = i64::MAX as u64;

    fn since(store: &Efficiency, from_ms: u64) -> Vec<StoredTask> {
        let range = TaskRange {
            from_ms,
            to_ms: END_MS,
            kind: None,
        };
        store.tasks(&range, ALL_TASKS, |_| true).unwrap()
    }

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_owned());
        (temp, dir)
    }

    fn usage(purpose: UsagePurpose, model: &str) -> ModelUse {
        ModelUse {
            purpose,
            provider: PROVIDER.into(),
            model: model.into(),
            effort: EFFORT.into(),
            subscription: false,
            steps: 3,
            input: 100,
            cache_read: 2_000,
            cache_write: 50,
            output: 400,
            reasoning: 120,
            reasoning_estimated: (purpose == UsagePurpose::Chat).then_some(true),
            cost: COST,
            unpriced: 0,
        }
    }

    fn turn(session: SessionId, started_at_ms: u64) -> TurnRecord {
        TurnRecord {
            session_id: session,
            prompt_id: MessageId::generate(),
            invocation_id: None,
            parent_prompt: None,
            started_at_ms,
            ended_at_ms: started_at_ms + TURN_MS,
            cwd: CWD.into(),
            origin: TurnOrigin::User,
            end: TurnEnd::Finished,
            tool_calls: 7,
            tool_errors: 1,
            wrote_files: false,
            models: vec![
                usage(UsagePurpose::Chat, MODEL),
                usage(UsagePurpose::Compaction, OTHER_MODEL),
            ],
        }
    }

    fn child(parent: &TurnRecord) -> TurnRecord {
        TurnRecord {
            invocation_id: Some(INVOCATION.into()),
            parent_prompt: Some(parent.prompt_id),
            ..turn(parent.session_id, parent.started_at_ms)
        }
    }

    fn task(session: SessionId) -> TaskRecord {
        TaskRecord {
            session_id: session,
            kind: TaskKind::Main,
            started_at_ms: START,
            closed_at_ms: START + TURN_MS,
            close_reason: CloseReason::NewRequest,
            outcome: TaskOutcome::Succeeded,
            outcome_source: OutcomeSource::Judge,
            confirmed: true,
            uncertain: false,
            turns: 1,
            corrections: 0,
            provider: PROVIDER.into(),
            model: MODEL.into(),
            effort: EFFORT.into(),
            mixed: false,
            task_type: Some(TaskType::BugFix),
            size: Some(2),
            cwd: CWD.into(),
            steps: 3,
            tool_calls: 7,
            tool_errors: 1,
            input: 100,
            cache_read: 2_000,
            cache_write: 50,
            output: 400,
            reasoning: 120,
            reasoning_estimated: Some(true),
            cost: COST,
            unpriced: 0,
            subscription: false,
            subagent_cost: 0.0,
            compaction_cost: 0.0,
            duration_ms: TURN_MS,
        }
    }

    #[test_case(TurnEnd::Finished, TurnOrigin::User, false; "finished prompt")]
    #[test_case(TurnEnd::Finished, TurnOrigin::User, true; "prompt that wrote files")]
    #[test_case(TurnEnd::Steered, TurnOrigin::Steer, false; "steered message")]
    #[test_case(TurnEnd::MaxSteps, TurnOrigin::Automatic, false; "automatic run out of steps")]
    fn deferred_turns_round_trip(end: TurnEnd, origin: TurnOrigin, wrote_files: bool) {
        let (_temp, dir) = state();
        let record = TurnRecord {
            end,
            origin,
            wrote_files,
            ..turn(SessionId::generate(), START)
        };
        deferred::hold(&dir, DeferredRow::EfficiencyTurn(record.clone()));
        deferred::flush(&dir).unwrap();

        let stored = Efficiency::open_read_only(&dir)
            .unwrap()
            .unwrap()
            .unsettled()
            .unwrap();

        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].record, record);
        assert_eq!(stored[0].rewound_at_ms, None);
        assert_eq!(stored[0].judged_at_ms, None);
        assert!(stored[0].labels.is_empty());
    }

    #[test]
    fn recording_a_turn_again_replaces_it() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let first = turn(SessionId::generate(), START);
        store.append(&first).unwrap();
        let again = TurnRecord {
            models: vec![usage(UsagePurpose::Chat, OTHER_MODEL)],
            ..first
        };

        store.append(&again).unwrap();

        let stored = store.unsettled().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].record, again);
    }

    #[test]
    fn recording_a_settled_turn_again_keeps_the_settled_one() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let first = turn(SessionId::generate(), START);
        store.append(&first).unwrap();
        let turns = store
            .unsettled()
            .unwrap()
            .iter()
            .map(|turn| turn.id)
            .collect();
        store
            .settle(&[Settlement::Skip { turns }], START + TURN_MS)
            .unwrap();

        store.append(&first).unwrap();

        assert!(store.unsettled().unwrap().is_empty());
    }

    #[test]
    fn rewinding_a_settled_turn_abandons_its_task() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        let rewound = turn(session, START);
        let kept = turn(session, START + TURN_MS);
        store.append(&rewound).unwrap();
        store.append(&kept).unwrap();
        let turns = store.unsettled().unwrap();
        let settled = |turn: &StoredTurn| Settlement::Task {
            task: Box::new(task(session)),
            turns: vec![turn.id],
        };
        store
            .settle(&[settled(&turns[0]), settled(&turns[1])], START)
            .unwrap();

        mark_rewound(
            store.database.connection(),
            session,
            [&rewound.prompt_id],
            START + 2 * TURN_MS,
        )
        .unwrap();

        let outcomes: Vec<(TaskOutcome, OutcomeSource)> = since(&store, START)
            .iter()
            .map(|task| (task.task.outcome, task.task.outcome_source))
            .collect();
        assert_eq!(
            outcomes,
            [
                (task(session).outcome, task(session).outcome_source),
                (TaskOutcome::Abandoned, OutcomeSource::Signal),
            ]
        );
    }

    #[test]
    fn settled_turns_leave_the_unsettled_list_and_tasks_list_newest_first() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        store.append(&turn(session, START)).unwrap();
        store.append(&turn(session, START + TURN_MS)).unwrap();
        let turns: Vec<i64> = store
            .unsettled()
            .unwrap()
            .iter()
            .map(|turn| turn.id)
            .collect();
        let older = task(session);
        let newer = TaskRecord {
            closed_at_ms: older.closed_at_ms + TURN_MS,
            ..task(session)
        };

        let ids = store
            .settle(
                &[
                    Settlement::Task {
                        task: Box::new(older.clone()),
                        turns: vec![turns[0]],
                    },
                    Settlement::Task {
                        task: Box::new(newer.clone()),
                        turns: Vec::new(),
                    },
                    Settlement::Skip {
                        turns: vec![turns[1]],
                    },
                ],
                START + 2 * TURN_MS,
            )
            .unwrap();

        assert!(store.unsettled().unwrap().is_empty());
        let tasks = since(&store, START);
        assert_eq!(
            tasks.iter().map(|task| task.id).collect::<Vec<_>>(),
            [ids[1], ids[0]]
        );
        assert_eq!([&tasks[0].task, &tasks[1].task], [&newer, &older]);
        assert!(since(&store, newer.closed_at_ms + 1).is_empty());
    }

    #[test]
    fn tasks_are_read_by_range_kind_and_filter_up_to_the_limit() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        let at = |step: u64, kind: TaskKind, cwd: &str| Settlement::Task {
            task: Box::new(TaskRecord {
                kind,
                closed_at_ms: START + step * TURN_MS,
                cwd: cwd.into(),
                ..task(session)
            }),
            turns: Vec::new(),
        };
        store
            .settle(
                &[
                    at(1, TaskKind::Main, CWD),
                    at(2, TaskKind::Subagent, CWD),
                    at(3, TaskKind::Main, OTHER_CWD),
                    at(4, TaskKind::Main, CWD),
                    at(5, TaskKind::Main, CWD),
                ],
                START,
            )
            .unwrap();
        let range = TaskRange {
            from_ms: START + TURN_MS,
            to_ms: START + 5 * TURN_MS,
            kind: Some(TaskKind::Main),
        };

        let tasks = store.tasks(&range, 2, |task| task.cwd == CWD).unwrap();

        let closed: Vec<u64> = tasks.iter().map(|task| task.task.closed_at_ms).collect();
        assert_eq!(closed, [START + 4 * TURN_MS, START + TURN_MS]);
    }

    #[test]
    fn only_unsettled_unjudged_turns_still_on_record_await_the_judge() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        for step in 0..4 {
            store
                .append(&turn(session, START + step * TURN_MS))
                .unwrap();
        }
        let turns = store.unsettled().unwrap();
        store
            .append(&TurnRecord {
                origin: TurnOrigin::Automatic,
                ..turn(session, START)
            })
            .unwrap();
        store
            .append(&TurnRecord {
                origin: TurnOrigin::Steer,
                ..child(&turns[3].record)
            })
            .unwrap();
        store
            .record_judgement(turns[0].id, &[], None, 0, START)
            .unwrap();
        store
            .settle(
                &[Settlement::Skip {
                    turns: vec![turns[1].id],
                }],
                START,
            )
            .unwrap();
        mark_rewound(
            store.database.connection(),
            session,
            [&turns[2].record.prompt_id],
            START,
        )
        .unwrap();

        assert_eq!(store.awaiting_judge().unwrap(), 1);
    }

    #[test]
    fn a_task_reads_the_labels_of_its_own_turns_and_the_files_they_wrote() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        store
            .append(&TurnRecord {
                wrote_files: true,
                ..turn(session, START)
            })
            .unwrap();
        store.append(&turn(session, START + TURN_MS)).unwrap();
        store.append(&turn(session, START + 2 * TURN_MS)).unwrap();
        let turns = store.unsettled().unwrap();
        let judged = |turn: &StoredTurn, label: &str| {
            let labels = [Label {
                question: NEXT_PROMPT.into(),
                label: label.into(),
                probability: PROBABILITY,
            }];
            store
                .record_judgement(turn.id, &labels, None, 0, START)
                .unwrap();
            labels[0].clone()
        };
        let first = judged(&turns[0], CORRECTION);
        let second = judged(&turns[1], NO);
        judged(&turns[2], YES);
        let ids = store
            .settle(
                &[
                    Settlement::Task {
                        task: Box::new(task(session)),
                        turns: vec![turns[0].id, turns[1].id],
                    },
                    Settlement::Task {
                        task: Box::new(task(session)),
                        turns: vec![turns[2].id],
                    },
                ],
                START,
            )
            .unwrap();

        let labels = store.task_labels(ids[0]).unwrap();

        let written = Label {
            question: FILES_WRITTEN.into(),
            label: YES.into(),
            probability: CERTAIN,
        };
        assert_eq!(labels, [written, first, second]);
        assert!(turns[0].record.wrote_files);
        assert!(
            !turns[0]
                .labels
                .iter()
                .any(|label| label.question == FILES_WRITTEN)
        );
    }

    #[test]
    fn a_settlement_whose_turns_another_process_settled_is_skipped() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        store.append(&turn(session, START)).unwrap();
        let turns: Vec<i64> = store
            .unsettled()
            .unwrap()
            .iter()
            .map(|turn| turn.id)
            .collect();
        let settlement = Settlement::Task {
            task: Box::new(task(session)),
            turns,
        };
        store
            .settle(slice::from_ref(&settlement), START + TURN_MS)
            .unwrap();

        let again = store.settle(&[settlement], START + 2 * TURN_MS).unwrap();

        assert!(again.is_empty());
        assert_eq!(since(&store, START).len(), 1);
    }

    #[test]
    fn judgements_keep_labels_and_add_up_judge_spend() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        store.append(&turn(session, START)).unwrap();
        store.append(&turn(session, START + TURN_MS)).unwrap();
        let turns = store.unsettled().unwrap();
        let labels = [Label {
            question: NEXT_PROMPT.into(),
            label: CORRECTION.into(),
            probability: PROBABILITY,
        }];
        let judged_at = START + 2 * TURN_MS;

        store
            .record_judgement(
                turns[0].id,
                &labels,
                Some(JUDGE_COST),
                JUDGE_TOKENS,
                judged_at,
            )
            .unwrap();
        store
            .record_judgement(turns[1].id, &[], None, 0, judged_at)
            .unwrap();

        let stored = store.unsettled().unwrap();
        assert_eq!(stored[0].labels, labels);
        assert_eq!(stored[0].judged_at_ms, Some(judged_at));
        assert!(stored[1].labels.is_empty());
        let spend = store.judge_spend(START, END_MS).unwrap();
        assert_eq!(
            (spend.turns, spend.cost, spend.tokens, spend.unpriced),
            (2, JUDGE_COST, JUDGE_TOKENS, 1)
        );
        assert_eq!(store.judge_spend(judged_at + 1, END_MS).unwrap().turns, 0);
        assert_eq!(store.judge_spend(START, judged_at).unwrap().turns, 0);
    }

    #[test]
    fn rewinding_marks_the_turn_and_its_subagent_turns_only() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        let rewound = turn(session, START);
        let kept = turn(session, START + TURN_MS);
        let elsewhere = TurnRecord {
            prompt_id: rewound.prompt_id,
            ..turn(SessionId::generate(), START)
        };
        for record in [&rewound, &child(&rewound), &kept, &child(&kept), &elsewhere] {
            store.append(record).unwrap();
        }
        let at = START + 2 * TURN_MS;

        mark_rewound(
            store.database.connection(),
            session,
            [&rewound.prompt_id],
            at,
        )
        .unwrap();

        let marked: Vec<bool> = store
            .unsettled()
            .unwrap()
            .iter()
            .filter(|turn| turn.record.session_id == session)
            .map(|turn| turn.rewound_at_ms == Some(at))
            .collect();
        assert_eq!(marked, [true, true, false, false]);
        assert_eq!(store.children(session, rewound.prompt_id).unwrap().len(), 1);
        assert!(
            store
                .unsettled()
                .unwrap()
                .iter()
                .all(|turn| turn.record.session_id == session || turn.rewound_at_ms.is_none())
        );
    }

    #[test]
    fn turns_past_the_age_limit_go_with_their_tasks() {
        let (_temp, dir) = state();
        let store = Efficiency::open(&dir).unwrap();
        let session = SessionId::generate();
        store.append(&turn(session, START)).unwrap();
        let old = store.unsettled().unwrap()[0].id;
        store
            .settle(
                &[Settlement::Task {
                    task: Box::new(task(session)),
                    turns: vec![old],
                }],
                START + TURN_MS,
            )
            .unwrap();
        let later = START + TURN_MS + MAX_AGE.as_millis() as u64 + 1;

        store.append(&turn(session, later)).unwrap();

        let stored = store.unsettled().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].record.started_at_ms, later);
        assert!(since(&store, 0).is_empty());
    }
}
