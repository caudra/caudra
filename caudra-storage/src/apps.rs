//! Installed apps: each one's namespace, its key-value state and the ledger
//! of its tool calls. A run is recorded as started before the call does
//! anything, and its state writes commit in the same transaction that
//! finishes it, so no state changes without a ledger row that says why. A run
//! still started is one whose outcome is unknown; nothing retries it. App
//! source lives outside the database.

use std::fmt;
use std::str::FromStr;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::now_millis;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::{AppId, AppRunId};
use crate::sessions::{SessionDatabase, SessionError, from_i64, id_from_row, to_i64};

const CLOCK_FIELD: &str = "app clock";
const STATE_VERSION_FIELD: &str = "app_installations.state_version";
const INSTALLED_AT_FIELD: &str = "app_installations.created_at";
const INSTALLATION_UPDATED_AT_FIELD: &str = "app_installations.updated_at";
const STATE_CLOCK_FIELD: &str = "app_installations.state_clock";
const REVISION_FIELD: &str = "app_state.revision";
const VALUE_BYTES_FIELD: &str = "app_state.value";
const KEY_BYTES_FIELD: &str = "app_state.key";
const USAGE_FIELD: &str = "app_state usage";
const LIMIT_FIELD: &str = "app_state list limit";
const PRINCIPAL_FIELD: &str = "app_runs.principal";
const STATUS_FIELD: &str = "app_runs.status";
const STARTED_AT_FIELD: &str = "app_runs.started_at";
const FINISHED_AT_FIELD: &str = "app_runs.finished_at";
const GRANTED_AT_FIELD: &str = "app_bindings.granted_at";
const CONFLICT_ERROR: &str = "state_conflict";
const LIMIT_ERROR: &str = "state_limit";
const STATE_VERSION_ERROR: &str = "state_version";

pub(crate) const TABLES: &str = r#"
CREATE TABLE app_installations (
    id            BLOB PRIMARY KEY NOT NULL,
    name          TEXT NOT NULL UNIQUE,
    state_version INTEGER NOT NULL DEFAULT 0,
    state_clock   INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
) STRICT;
CREATE TABLE app_state (
    installation BLOB NOT NULL REFERENCES app_installations(id) ON DELETE CASCADE,
    key          TEXT NOT NULL,
    value        TEXT NOT NULL CHECK(json_valid(value)),
    revision     INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL,
    PRIMARY KEY (installation, key)
) STRICT, WITHOUT ROWID;
CREATE TABLE app_runs (
    id           BLOB PRIMARY KEY NOT NULL,
    installation BLOB NOT NULL REFERENCES app_installations(id) ON DELETE CASCADE,
    revision     TEXT NOT NULL,
    tool         TEXT NOT NULL,
    principal    TEXT NOT NULL CHECK(principal IN ('session', 'device', 'command_line', 'trigger')),
    principal_id TEXT,
    status       TEXT NOT NULL CHECK(status IN ('started', 'completed', 'failed', 'refused')),
    input_digest TEXT,
    effects      TEXT CHECK(json_valid(effects)),
    outcome      TEXT CHECK(json_valid(outcome)),
    started_at   INTEGER NOT NULL,
    finished_at  INTEGER
) STRICT;
CREATE INDEX app_runs_installation ON app_runs(installation, started_at, id);
CREATE TABLE app_bindings (
    installation    BLOB NOT NULL REFERENCES app_installations(id) ON DELETE CASCADE,
    role            TEXT NOT NULL,
    service         TEXT NOT NULL,
    connection      TEXT NOT NULL,
    label           TEXT NOT NULL,
    identity        TEXT NOT NULL,
    granted_methods TEXT NOT NULL CHECK(json_valid(granted_methods)),
    revision        TEXT NOT NULL,
    granted_at      INTEGER NOT NULL,
    PRIMARY KEY (installation, role)
) STRICT, WITHOUT ROWID;
CREATE TABLE app_ui_approvals (
    installation BLOB NOT NULL REFERENCES app_installations(id) ON DELETE CASCADE,
    tool         TEXT NOT NULL,
    fingerprint  TEXT NOT NULL,
    approved_at  INTEGER NOT NULL,
    PRIMARY KEY (installation, tool)
) STRICT, WITHOUT ROWID;
"#;

const INSTALL: &str = "INSERT INTO app_installations (id, name, created_at, updated_at) \
     VALUES (?1, ?2, ?3, ?3) ON CONFLICT (name) DO NOTHING";
macro_rules! installation_columns {
    () => {
        "SELECT id, name, state_version, created_at, updated_at, state_clock FROM app_installations"
    };
}
const SELECT_INSTALLATION: &str = concat!(installation_columns!(), " WHERE name = ?1");
const SELECT_INSTALLATIONS: &str = concat!(installation_columns!(), " ORDER BY name");
const UNINSTALL: &str = "DELETE FROM app_installations WHERE id = ?1";
const RAISE_STATE_VERSION: &str = "UPDATE app_installations SET state_version = ?2, \
     updated_at = ?3 WHERE id = ?1 AND state_version < ?2";
const SELECT_STATE_VERSION: &str = "SELECT state_version FROM app_installations WHERE id = ?1";

const STATE_GET: &str =
    "SELECT value, revision FROM app_state WHERE installation = ?1 AND key = ?2";
const STATE_ENTRY: &str = "SELECT revision, length(CAST(value AS BLOB)) FROM app_state \
     WHERE installation = ?1 AND key = ?2";
const STATE_LIST_FROM: &str = "SELECT key, value, revision FROM app_state \
     WHERE installation = ?1 AND key >= ?2 AND key < ?3 ORDER BY key LIMIT ?4";
const STATE_LIST_AFTER: &str = "SELECT key, value, revision FROM app_state \
     WHERE installation = ?1 AND key > ?2 AND key < ?3 ORDER BY key LIMIT ?4";
const STATE_USAGE: &str = "SELECT coalesce(sum(length(CAST(key AS BLOB)) \
     + length(CAST(value AS BLOB))), 0) FROM app_state WHERE installation = ?1";
const TICK_STATE_CLOCK: &str = "UPDATE app_installations SET state_clock = state_clock + 1 \
     WHERE id = ?1 RETURNING state_clock";
const STATE_UPSERT: &str = "INSERT INTO app_state (installation, key, value, revision, updated_at) \
     VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (installation, key) DO UPDATE SET \
     value = excluded.value, revision = excluded.revision, updated_at = excluded.updated_at";
const STATE_DELETE: &str = "DELETE FROM app_state WHERE installation = ?1 AND key = ?2";

const BEGIN_RUN: &str = "INSERT INTO app_runs (id, installation, revision, tool, principal, \
     principal_id, status, input_digest, started_at) \
     SELECT ?1, ?2, ?3, ?4, ?5, ?6, 'started', ?7, ?8 \
     WHERE EXISTS (SELECT 1 FROM app_installations WHERE id = ?2)";
const RUN_STATE: &str = "SELECT installation, status FROM app_runs WHERE id = ?1";
const FINISH_RUN: &str =
    "UPDATE app_runs SET status = ?2, effects = ?3, outcome = ?4, finished_at = ?5 WHERE id = ?1";
const SELECT_RUNS: &str = "SELECT id, installation, revision, tool, principal, principal_id, \
     status, input_digest, effects, outcome, started_at, finished_at FROM app_runs \
     WHERE installation = ?1 AND (?2 IS NULL \
     OR (started_at, id) < (SELECT started_at, id FROM app_runs WHERE id = ?2)) \
     ORDER BY started_at DESC, id DESC LIMIT ?3";

const UNBIND_ALL: &str = "DELETE FROM app_bindings WHERE installation = ?1";
const BIND: &str = "INSERT INTO app_bindings (installation, role, service, connection, label, \
     identity, granted_methods, revision, granted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
     ON CONFLICT (installation, role) DO UPDATE SET service = excluded.service, \
     connection = excluded.connection, label = excluded.label, identity = excluded.identity, \
     granted_methods = excluded.granted_methods, revision = excluded.revision, \
     granted_at = excluded.granted_at";
const SELECT_BINDINGS: &str = "SELECT role, service, connection, label, identity, \
     granted_methods, revision, granted_at FROM app_bindings WHERE installation = ?1 ORDER BY role";
const OTHER_REVISION_BOUND: &str =
    "SELECT revision FROM app_bindings WHERE installation = ?1 AND revision != ?2 LIMIT 1";
const APPROVE_UI_TOOL: &str = "INSERT INTO app_ui_approvals (installation, tool, fingerprint, \
     approved_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (installation, tool) DO UPDATE SET \
     fingerprint = excluded.fingerprint, approved_at = excluded.approved_at";
const SELECT_UI_APPROVAL: &str =
    "SELECT fingerprint FROM app_ui_approvals WHERE installation = ?1 AND tool = ?2";

text_enum!(Principal as "app run principal" {
    Session = "session",
    Device = "device",
    CommandLine = "command_line",
    Trigger = "trigger",
});

text_enum!(RunStatus as "app run status" {
    Started = "started",
    Completed = "completed",
    Failed = "failed",
    Refused = "refused",
});

/// How a run ended, as its caller reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    Completed,
    Failed,
    Refused,
}

impl From<RunEnd> for RunStatus {
    fn from(end: RunEnd) -> Self {
        match end {
            RunEnd::Completed => Self::Completed,
            RunEnd::Failed => Self::Failed,
            RunEnd::Refused => Self::Refused,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub id: AppId,
    pub name: String,
    /// The version of the app's state layout, which the app's own migrations
    /// move forward.
    pub state_version: u64,
    /// Unix milliseconds.
    pub created_at: u64,
    /// Unix milliseconds.
    pub updated_at: u64,
    /// Moves with every state write that commits.
    pub state_clock: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateEntry {
    /// JSON text.
    pub value: String,
    /// The installation's state clock when the key was last written. Every
    /// write and delete of the installation's state advances the clock, so a
    /// revision is never given twice, even to a key deleted and written again.
    pub revision: u64,
}

/// What a state write needs to find before it applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    Any,
    Absent,
    /// The key's entry is at this revision. Revisions grow across the whole
    /// installation, not per key, so one names a single write of the key.
    Revision(u64),
}

impl Expect {
    fn admits(self, found: Option<u64>) -> bool {
        match self {
            Self::Any => true,
            Self::Absent => found.is_none(),
            Self::Revision(revision) => found == Some(revision),
        }
    }
}

impl fmt::Display for Expect {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => formatter.write_str("any revision"),
            Self::Absent => formatter.write_str("no entry"),
            Self::Revision(revision) => write!(formatter, "revision {revision}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateWrite {
    pub key: String,
    /// JSON text, or `None` to delete the key.
    pub value: Option<String>,
    pub expect: Expect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStart<'a> {
    pub installation: AppId,
    /// The digest of the source revision the call runs.
    pub revision: &'a str,
    pub tool: &'a str,
    pub principal: Principal,
    /// The session id, device id or trigger name the principal is.
    pub principal_id: Option<&'a str>,
    pub input_digest: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFinish {
    pub status: RunEnd,
    /// JSON text, already redacted.
    pub effects: Option<String>,
    /// JSON text: a summary of the result, or the error.
    pub outcome: Option<String>,
    /// Applied in order, whatever the status, unless one is refused.
    pub writes: Vec<StateWrite>,
    /// The installation's state version the call ran against. When the
    /// installation has moved on since, no write applies.
    pub state_version: u64,
}

/// Why a run's state writes were refused. The run is finished as failed
/// with this as its outcome, and none of its writes apply.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StateRefusal {
    #[error(
        "state key {key:?} expected {expected} but found {}",
        found.map_or(Expect::Absent, Expect::Revision)
    )]
    Conflict {
        key: String,
        expected: Expect,
        found: Option<u64>,
    },
    #[error(
        "state would take {would_use} bytes of keys and values, over the app's limit of {limit}"
    )]
    OverLimit { would_use: u64, limit: u64 },
    #[error(
        "the app's state moved to version {found} while the call ran against version {expected}"
    )]
    StateVersion { expected: u64, found: u64 },
}

impl StateRefusal {
    fn outcome(&self) -> String {
        let message = self.to_string();
        match self {
            Self::Conflict { key, found, .. } => json!({
                "error": CONFLICT_ERROR, "message": message, "key": key, "found_revision": found,
            }),
            Self::OverLimit { would_use, limit } => json!({
                "error": LIMIT_ERROR, "message": message, "would_use": would_use, "limit": limit,
            }),
            Self::StateVersion { expected, found } => json!({
                "error": STATE_VERSION_ERROR, "message": message, "expected": expected, "found": found,
            }),
        }
        .to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishOutcome {
    /// Every write applied and the run took the status its caller gave.
    Applied,
    /// No write applied and the run finished as failed.
    Refused(StateRefusal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    pub id: AppRunId,
    pub installation: AppId,
    pub revision: String,
    pub tool: String,
    pub principal: Principal,
    pub principal_id: Option<String>,
    pub status: RunStatus,
    pub input_digest: Option<String>,
    pub effects: Option<String>,
    pub outcome: Option<String>,
    /// Unix milliseconds.
    pub started_at: u64,
    /// Unix milliseconds, `None` while the run is started.
    pub finished_at: Option<u64>,
}

/// One of an app's roles bound to one of the user's connections, and what
/// the user granted it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppBinding {
    pub role: String,
    /// The integration the role names, such as `jira`.
    pub service: String,
    /// The connection's id.
    pub connection: String,
    /// How the connection is shown, such as its host.
    pub label: String,
    /// The user the connection signed in as when the role was bound, empty when the service
    /// named none.
    pub identity: String,
    /// The HTTP methods granted, such as `["GET", "HEAD"]`.
    pub methods: Vec<String>,
    /// The revision active when the grant was made.
    pub revision: String,
    /// Unix milliseconds; set when the binding is written.
    pub granted_at: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error("an app named {0:?} is already installed")]
    NameTaken(String),
    #[error("app {0} is not installed")]
    NotInstalled(AppId),
    #[error("app run {0} is not in the ledger")]
    RunNotFound(AppRunId),
    #[error("app run {run} already finished as {status}")]
    AlreadyFinished { run: AppRunId, status: RunStatus },
    #[error("app binding {role} holds unreadable methods: {reason}")]
    InvalidBinding { role: String, reason: String },
    #[error(
        "the app's roles are bound for revision {bound}, not {expected}: read apps.list() and bind again"
    )]
    BoundElsewhere { expected: String, bound: String },
}

impl From<rusqlite::Error> for AppError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

impl SessionDatabase {
    pub fn install_app(&self, name: &str) -> Result<AppId, AppError> {
        let id = AppId::generate();
        let inserted = self.connection().prepare_cached(INSTALL)?.execute(params![
            id.as_bytes().as_slice(),
            name,
            now()?
        ])?;
        if inserted == 0 {
            return Err(AppError::NameTaken(name.to_owned()));
        }
        Ok(id)
    }

    pub fn app_installation(&self, name: &str) -> Result<Option<Installation>, AppError> {
        let mut statement = self.connection().prepare_cached(SELECT_INSTALLATION)?;
        let mut rows = statement.query([name])?;
        rows.next()?.map(installation_from_row).transpose()
    }

    /// Every installed app, by name.
    pub fn app_installations(&self) -> Result<Vec<Installation>, AppError> {
        let mut statement = self.connection().prepare_cached(SELECT_INSTALLATIONS)?;
        let mut rows = statement.query([])?;
        let mut installations = Vec::new();
        while let Some(row) = rows.next()? {
            installations.push(installation_from_row(row)?);
        }
        Ok(installations)
    }

    /// Removes the app with its state and its run ledger.
    pub fn uninstall_app(&self, app: AppId) -> Result<(), AppError> {
        let deleted = self
            .connection()
            .prepare_cached(UNINSTALL)?
            .execute([app.as_bytes().as_slice()])?;
        if deleted == 0 {
            return Err(AppError::NotInstalled(app));
        }
        Ok(())
    }

    /// Moves the app's state version up to `version` unless it is there
    /// already, never down, and returns the version it holds after.
    pub fn raise_app_state_version(&self, app: AppId, version: u64) -> Result<u64, AppError> {
        self.connection()
            .prepare_cached(RAISE_STATE_VERSION)?
            .execute(params![
                app.as_bytes().as_slice(),
                to_i64(version, STATE_VERSION_FIELD)?,
                now()?
            ])?;
        state_version(self.connection(), app)
    }

    pub fn app_state_get(&self, app: AppId, key: &str) -> Result<Option<StateEntry>, AppError> {
        let mut statement = self.connection().prepare_cached(STATE_GET)?;
        let mut rows = statement.query(params![app.as_bytes().as_slice(), key])?;
        rows.next()?
            .map(|row| state_entry_from_row(row, 0))
            .transpose()
    }

    /// Up to `limit` entries whose keys start with `prefix`, taken literally,
    /// in key order and after the key `after` when one is given.
    pub fn app_state_list(
        &self,
        app: AppId,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, StateEntry)>, AppError> {
        let (sql, lower) = match after {
            Some(after) if after >= prefix => (STATE_LIST_AFTER, after),
            _ => (STATE_LIST_FROM, prefix),
        };
        // SQLite orders every text below every blob.
        let upper = prefix_successor(prefix).map_or(SqlValue::Blob(Vec::new()), SqlValue::Text);
        let mut statement = self.connection().prepare_cached(sql)?;
        let mut rows = statement.query(params![
            app.as_bytes().as_slice(),
            lower,
            upper,
            to_i64(limit, LIMIT_FIELD)?
        ])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            entries.push((row.get(0)?, state_entry_from_row(row, 1)?));
        }
        Ok(entries)
    }

    /// The UTF-8 bytes of every key and value the app stores, which its
    /// limit bounds.
    pub fn app_state_usage(&self, app: AppId) -> Result<u64, AppError> {
        Ok(state_usage(self.connection(), app)?)
    }

    /// Records a call as started, before it does anything.
    pub fn begin_app_run(&self, start: RunStart<'_>) -> Result<AppRunId, AppError> {
        let id = AppRunId::generate();
        let inserted = self
            .connection()
            .prepare_cached(BEGIN_RUN)?
            .execute(params![
                id.as_bytes().as_slice(),
                start.installation.as_bytes().as_slice(),
                start.revision,
                start.tool,
                start.principal.as_str(),
                start.principal_id,
                start.input_digest,
                now()?
            ])?;
        if inserted == 0 {
            return Err(AppError::NotInstalled(start.installation));
        }
        Ok(id)
    }

    /// Applies the run's state writes and finishes it in one transaction. A
    /// write whose expectation fails, writes that grow the state over
    /// `limit_bytes`, or a state version moved on since the call started,
    /// apply nothing and finish the run as failed instead.
    pub fn finish_app_run(
        &self,
        run: AppRunId,
        finish: RunFinish,
        limit_bytes: u64,
    ) -> Result<FinishOutcome, AppError> {
        let now = now()?;
        let mut transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let (installation, status) = run_state(&transaction, run)?;
        if status != RunStatus::Started {
            return Err(AppError::AlreadyFinished { run, status });
        }
        let found = state_version(&transaction, installation)?;
        let savepoint = transaction.savepoint()?;
        let refusal = match found == finish.state_version {
            true => apply_writes(&savepoint, installation, &finish.writes, limit_bytes, now)?,
            false => Some(StateRefusal::StateVersion {
                expected: finish.state_version,
                found,
            }),
        };
        let (status, outcome) = match &refusal {
            None => {
                savepoint.commit()?;
                (RunStatus::from(finish.status), finish.outcome)
            }
            Some(refusal) => {
                // A savepoint that finishes uncommitted rolls back.
                savepoint.finish()?;
                (RunStatus::Failed, Some(refusal.outcome()))
            }
        };
        transaction.prepare_cached(FINISH_RUN)?.execute(params![
            run.as_bytes().as_slice(),
            status.as_str(),
            finish.effects,
            outcome,
            now
        ])?;
        transaction.commit()?;
        Ok(refusal.map_or(FinishOutcome::Applied, FinishOutcome::Refused))
    }

    /// Replaces every binding of the app with `bindings`, in one transaction.
    pub fn set_app_bindings(&self, app: AppId, bindings: &[AppBinding]) -> Result<(), AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        transaction
            .prepare_cached(UNBIND_ALL)?
            .execute([app.as_bytes().as_slice()])?;
        for binding in bindings {
            bind(&transaction, app, binding, now)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Binds one role, in place of any binding it had, unless a role of the app is bound for
    /// another revision than `binding`'s: a publish or rollback since rebound them all.
    pub fn bind_app_role(&self, app: AppId, binding: &AppBinding) -> Result<(), AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let bound: Option<String> = transaction
            .prepare_cached(OTHER_REVISION_BOUND)?
            .query_row(
                params![app.as_bytes().as_slice(), binding.revision],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(bound) = bound {
            return Err(AppError::BoundElsewhere {
                expected: binding.revision.clone(),
                bound,
            });
        }
        bind(&transaction, app, binding, now)?;
        transaction.commit()?;
        Ok(())
    }

    /// The app's bindings, by role.
    pub fn app_bindings(&self, app: AppId) -> Result<Vec<AppBinding>, AppError> {
        let mut statement = self.connection().prepare_cached(SELECT_BINDINGS)?;
        let mut rows = statement.query([app.as_bytes().as_slice()])?;
        let mut bindings = Vec::new();
        while let Some(row) = rows.next()? {
            let role: String = row.get(0)?;
            let methods: String = row.get(5)?;
            let methods =
                serde_json::from_str(&methods).map_err(|error| AppError::InvalidBinding {
                    role: role.clone(),
                    reason: error.to_string(),
                })?;
            bindings.push(AppBinding {
                role,
                service: row.get(1)?,
                connection: row.get(2)?,
                label: row.get(3)?,
                identity: row.get(4)?,
                methods,
                revision: row.get(6)?,
                granted_at: from_i64(row.get(7)?, GRANTED_AT_FIELD)?,
            });
        }
        Ok(bindings)
    }

    /// Remembers that the user approved the web UI calling `tool` of the app
    /// as long as the tool and the app's authority match `fingerprint`.
    pub fn approve_app_ui_tool(
        &self,
        app: AppId,
        tool: &str,
        fingerprint: &str,
    ) -> Result<(), AppError> {
        self.connection()
            .prepare_cached(APPROVE_UI_TOOL)?
            .execute(params![
                app.as_bytes().as_slice(),
                tool,
                fingerprint,
                now()?
            ])?;
        Ok(())
    }

    /// The fingerprint the web UI's calls of `tool` were last approved for.
    pub fn app_ui_approval(&self, app: AppId, tool: &str) -> Result<Option<String>, AppError> {
        Ok(self
            .connection()
            .prepare_cached(SELECT_UI_APPROVAL)?
            .query_row(params![app.as_bytes().as_slice(), tool], |row| row.get(0))
            .optional()?)
    }

    /// Up to `limit` of the app's runs, newest first, before the run `before`
    /// when one is given.
    pub fn app_runs(
        &self,
        app: AppId,
        before: Option<AppRunId>,
        limit: usize,
    ) -> Result<Vec<RunRecord>, AppError> {
        let mut statement = self.connection().prepare_cached(SELECT_RUNS)?;
        let mut rows = statement.query(params![
            app.as_bytes().as_slice(),
            before.as_ref().map(|run| run.as_bytes().as_slice()),
            to_i64(limit, LIMIT_FIELD)?
        ])?;
        let mut runs = Vec::new();
        while let Some(row) = rows.next()? {
            runs.push(RunRecord {
                id: id_from_row(row, 0)?,
                installation: id_from_row(row, 1)?,
                revision: row.get(2)?,
                tool: row.get(3)?,
                principal: parse_column(row, 4, PRINCIPAL_FIELD)?,
                principal_id: row.get(5)?,
                status: parse_column(row, 6, STATUS_FIELD)?,
                input_digest: row.get(7)?,
                effects: row.get(8)?,
                outcome: row.get(9)?,
                started_at: from_i64(row.get(10)?, STARTED_AT_FIELD)?,
                finished_at: row
                    .get::<_, Option<i64>>(11)?
                    .map(|at| from_i64(at, FINISHED_AT_FIELD))
                    .transpose()?,
            });
        }
        Ok(runs)
    }
}

fn bind(
    connection: &Connection,
    app: AppId,
    binding: &AppBinding,
    now: i64,
) -> Result<(), AppError> {
    let methods =
        serde_json::to_string(&binding.methods).map_err(|error| AppError::InvalidBinding {
            role: binding.role.clone(),
            reason: error.to_string(),
        })?;
    connection.prepare_cached(BIND)?.execute(params![
        app.as_bytes().as_slice(),
        binding.role,
        binding.service,
        binding.connection,
        binding.label,
        binding.identity,
        methods,
        binding.revision,
        now
    ])?;
    Ok(())
}

fn now() -> Result<i64, SessionError> {
    to_i64(now_millis(), CLOCK_FIELD)
}

fn installation_from_row(row: &Row<'_>) -> Result<Installation, AppError> {
    Ok(Installation {
        id: id_from_row(row, 0)?,
        name: row.get(1)?,
        state_version: from_i64(row.get(2)?, STATE_VERSION_FIELD)?,
        created_at: from_i64(row.get(3)?, INSTALLED_AT_FIELD)?,
        updated_at: from_i64(row.get(4)?, INSTALLATION_UPDATED_AT_FIELD)?,
        state_clock: from_i64(row.get(5)?, STATE_CLOCK_FIELD)?,
    })
}

fn state_entry_from_row(row: &Row<'_>, first: usize) -> Result<StateEntry, AppError> {
    Ok(StateEntry {
        value: row.get(first)?,
        revision: from_i64(row.get(first + 1)?, REVISION_FIELD)?,
    })
}

fn state_usage(connection: &Connection, app: AppId) -> Result<u64, SessionError> {
    let usage = connection
        .prepare_cached(STATE_USAGE)?
        .query_row([app.as_bytes().as_slice()], |row| row.get(0))?;
    from_i64(usage, USAGE_FIELD)
}

fn state_version(connection: &Connection, app: AppId) -> Result<u64, AppError> {
    let version: Option<i64> = connection
        .prepare_cached(SELECT_STATE_VERSION)?
        .query_row([app.as_bytes().as_slice()], |row| row.get(0))
        .optional()?;
    let version = version.ok_or(AppError::NotInstalled(app))?;
    Ok(from_i64(version, STATE_VERSION_FIELD)?)
}

fn run_state(connection: &Connection, run: AppRunId) -> Result<(AppId, RunStatus), AppError> {
    let mut statement = connection.prepare_cached(RUN_STATE)?;
    let mut rows = statement.query([run.as_bytes().as_slice()])?;
    let row = rows.next()?.ok_or(AppError::RunNotFound(run))?;
    Ok((id_from_row(row, 0)?, parse_column(row, 1, STATUS_FIELD)?))
}

/// Applies `writes` in order, stopping at the first refusal. The caller rolls
/// back what applied before it.
fn apply_writes(
    connection: &Connection,
    app: AppId,
    writes: &[StateWrite],
    limit_bytes: u64,
    now: i64,
) -> Result<Option<StateRefusal>, AppError> {
    let app_bytes = app.as_bytes().as_slice();
    let mut entry = connection.prepare_cached(STATE_ENTRY)?;
    let mut tick = connection.prepare_cached(TICK_STATE_CLOCK)?;
    let mut upsert = connection.prepare_cached(STATE_UPSERT)?;
    let mut delete = connection.prepare_cached(STATE_DELETE)?;
    let mut growth = 0_i64;
    for write in writes {
        let current: Option<(i64, i64)> = entry
            .query_row(params![app_bytes, write.key], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        let found = current
            .map(|(revision, _)| from_i64(revision, REVISION_FIELD))
            .transpose()?;
        if !write.expect.admits(found) {
            return Ok(Some(StateRefusal::Conflict {
                key: write.key.clone(),
                expected: write.expect,
                found,
            }));
        }
        let key_bytes = to_i64(write.key.len(), KEY_BYTES_FIELD)?;
        let before = current.map_or(0, |(_, value_bytes)| key_bytes + value_bytes);
        let revision: i64 = tick.query_row([app_bytes], |row| row.get(0))?;
        let after = match &write.value {
            Some(value) => {
                upsert.execute(params![app_bytes, write.key, value, revision, now])?;
                key_bytes + to_i64(value.len(), VALUE_BYTES_FIELD)?
            }
            None => {
                delete.execute(params![app_bytes, write.key])?;
                0
            }
        };
        growth += after - before;
    }
    if growth > 0 {
        let would_use = state_usage(connection, app)?;
        if would_use > limit_bytes {
            return Ok(Some(StateRefusal::OverLimit {
                would_use,
                limit: limit_bytes,
            }));
        }
    }
    Ok(None)
}

/// The least string above every string that starts with `prefix`, or `None`
/// when no string is. UTF-8 orders bytes as it orders code points, so SQLite's
/// BINARY collation agrees.
fn prefix_successor(prefix: &str) -> Option<String> {
    let mut successor = prefix.to_owned();
    while let Some(last) = successor.pop() {
        if let Some(next) = (u32::from(last) + 1..=u32::from(char::MAX)).find_map(char::from_u32) {
            successor.push(next);
            return Some(successor);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;

    const NAME: &str = "weather";
    const OTHER_NAME: &str = "notes";
    const REVISION: &str = "sha256:0123";
    const OTHER_REVISION: &str = "sha256:4567";
    const TOOL: &str = "forecast";
    const FINGERPRINT: &str = "approved-for-one-authority";
    const OTHER_FINGERPRINT: &str = "approved-for-another-authority";
    const TRIGGER: &str = "hourly";
    const INPUT_DIGEST: &str = "sha256:4567";
    const KEY: &str = "city";
    const OTHER_KEY: &str = "units";
    const VALUE: &str = "\"Lisbon\"";
    const OTHER_VALUE: &str = "\"Porto\"";
    const EFFECTS: &str = r#"[{"kind":"http","host":"api.example"}]"#;
    const OUTCOME: &str = r#"{"ok":true}"#;
    const LIMIT: u64 = 1024;
    const PAGE: usize = 10;
    const APPLIED: &str = "a finished run must apply its writes and take its status";
    const NOTHING_APPLIED: &str = "a refused run must apply none of its writes";
    const FAILED: &str = "a refused run must finish as failed and say why";
    const STALE_AFTER_RECREATE: &str =
        "a writer expecting a revision from before a delete must conflict with the recreated key";
    const LITERAL_PREFIX: &str = "a prefix must match literally";
    const CASCADE: &str = "uninstalling must remove the app's state, runs and bindings";
    const ROLE: &str = "tracker";
    const OTHER_ROLE: &str = "code";
    const SERVICE: &str = "jira";
    const CONNECTION: &str = "conn_01j2jxsb4pex5vsjsg42ctg1bz";
    const LABEL: &str = "team.atlassian.net";
    const IDENTITY: &str = "alice";
    const OTHER_CONNECTION: &str = "conn_01j2jxsb4pex5vsjsg42ctg1c0";
    const GET: &str = "GET";
    const POST: &str = "POST";
    const UNFINISHED: &str = "a run never finished must stay started and change no state";
    const NEWEST_FIRST: &str = "runs must list newest first, paging before a run";
    const NEVER_LOWERED: &str = "the state version must rise to a higher one and never fall";
    const STALE_VERSION: &str =
        "a run that started before the state version moved must apply nothing and fail";

    fn open(temp: &TempDir) -> SessionDatabase {
        SessionDatabase::open(&StateDir::from_path(temp.path().to_path_buf())).unwrap()
    }

    fn installed() -> (TempDir, SessionDatabase, AppId) {
        let temp = TempDir::new().unwrap();
        let database = open(&temp);
        let app = database.install_app(NAME).unwrap();
        (temp, database, app)
    }

    fn begin(database: &SessionDatabase, app: AppId) -> AppRunId {
        database
            .begin_app_run(RunStart {
                installation: app,
                revision: REVISION,
                tool: TOOL,
                principal: Principal::Trigger,
                principal_id: Some(TRIGGER),
                input_digest: Some(INPUT_DIGEST),
            })
            .unwrap()
    }

    fn put(key: &str, value: &str, expect: Expect) -> StateWrite {
        StateWrite {
            key: key.to_owned(),
            value: Some(value.to_owned()),
            expect,
        }
    }

    fn remove(key: &str) -> StateWrite {
        StateWrite {
            key: key.to_owned(),
            value: None,
            expect: Expect::Any,
        }
    }

    fn completed(writes: Vec<StateWrite>) -> RunFinish {
        RunFinish {
            status: RunEnd::Completed,
            effects: Some(EFFECTS.to_owned()),
            outcome: Some(OUTCOME.to_owned()),
            writes,
            state_version: 0,
        }
    }

    fn run(
        database: &SessionDatabase,
        app: AppId,
        limit_bytes: u64,
        writes: Vec<StateWrite>,
    ) -> FinishOutcome {
        let run = begin(database, app);
        database
            .finish_app_run(run, completed(writes), limit_bytes)
            .unwrap()
    }

    fn entry(value: &str, revision: u64) -> StateEntry {
        StateEntry {
            value: value.to_owned(),
            revision,
        }
    }

    fn entry_bytes(key: &str, value: &str) -> u64 {
        (key.len() + value.len()) as u64
    }

    #[test]
    fn installing_a_taken_name_is_refused() {
        let (_temp, database, app) = installed();

        let error = database.install_app(NAME).unwrap_err();

        assert!(
            matches!(&error, AppError::NameTaken(name) if name == NAME),
            "{error}"
        );
        let installation = database.app_installation(NAME).unwrap().unwrap();
        assert_eq!((installation.id, installation.state_version), (app, 0));
    }

    #[test]
    fn installations_list_by_name_with_their_state_version() {
        let (_temp, database, app) = installed();
        let other = database.install_app(OTHER_NAME).unwrap();

        database.raise_app_state_version(app, 3).unwrap();

        let listed: Vec<_> = database
            .app_installations()
            .unwrap()
            .into_iter()
            .map(|installation| (installation.id, installation.state_version))
            .collect();
        assert_eq!(listed, [(other, 0), (app, 3)]);
    }

    #[test_case(3, 3 ; "raised")]
    #[test_case(1, 2 ; "never_lowered")]
    fn the_state_version_only_moves_up(requested: u64, expected: u64) {
        let (_temp, database, app) = installed();
        database.raise_app_state_version(app, 2).unwrap();

        let version = database.raise_app_state_version(app, requested).unwrap();

        assert_eq!(version, expected, "{NEVER_LOWERED}");
        let installation = database.app_installation(NAME).unwrap().unwrap();
        assert_eq!(installation.state_version, expected, "{NEVER_LOWERED}");
    }

    #[test]
    fn a_run_started_before_a_state_version_bump_applies_nothing() {
        let (_temp, database, app) = installed();
        let run = begin(&database, app);
        database.raise_app_state_version(app, 1).unwrap();

        let outcome = database
            .finish_app_run(run, completed(vec![put(KEY, VALUE, Expect::Any)]), LIMIT)
            .unwrap();

        assert_eq!(
            outcome,
            FinishOutcome::Refused(StateRefusal::StateVersion {
                expected: 0,
                found: 1
            }),
            "{STALE_VERSION}"
        );
        assert_eq!(
            database.app_state_get(app, KEY).unwrap(),
            None,
            "{STALE_VERSION}"
        );
        let newest = database.app_runs(app, None, 1).unwrap().remove(0);
        assert_eq!(newest.status, RunStatus::Failed, "{STALE_VERSION}");
    }

    #[test]
    fn finishing_applies_the_writes_and_the_status_together() {
        let (_temp, database, app) = installed();
        run(&database, app, LIMIT, vec![put(KEY, VALUE, Expect::Absent)]);

        let outcome = run(
            &database,
            app,
            LIMIT,
            vec![
                put(KEY, OTHER_VALUE, Expect::Revision(1)),
                put(OTHER_KEY, VALUE, Expect::Any),
            ],
        );

        assert_eq!(outcome, FinishOutcome::Applied, "{APPLIED}");
        assert_eq!(
            database.app_state_get(app, KEY).unwrap(),
            Some(entry(OTHER_VALUE, 2)),
            "{APPLIED}"
        );
        assert_eq!(
            database.app_state_get(app, OTHER_KEY).unwrap(),
            Some(entry(VALUE, 3)),
            "{APPLIED}"
        );
        let newest = database.app_runs(app, None, 1).unwrap().remove(0);
        assert_eq!(newest.status, RunStatus::Completed, "{APPLIED}");
        assert_eq!(newest.effects.as_deref(), Some(EFFECTS));
        assert_eq!(newest.outcome.as_deref(), Some(OUTCOME));
        assert!(newest.finished_at.is_some(), "{APPLIED}");
    }

    #[test_case(Expect::Absent, Some(1) ; "absent_but_present")]
    #[test_case(Expect::Revision(2), Some(1) ; "stale_revision")]
    fn a_conflicting_expectation_applies_nothing(expect: Expect, found: Option<u64>) {
        let (_temp, database, app) = installed();
        run(&database, app, LIMIT, vec![put(KEY, VALUE, Expect::Absent)]);

        let outcome = run(
            &database,
            app,
            LIMIT,
            vec![
                put(OTHER_KEY, VALUE, Expect::Any),
                put(KEY, OTHER_VALUE, expect),
            ],
        );

        let refusal = StateRefusal::Conflict {
            key: KEY.to_owned(),
            expected: expect,
            found,
        };
        assert_eq!(outcome, FinishOutcome::Refused(refusal.clone()), "{FAILED}");
        assert_eq!(
            database.app_state_get(app, KEY).unwrap(),
            Some(entry(VALUE, 1)),
            "{NOTHING_APPLIED}"
        );
        assert_eq!(
            database.app_state_get(app, OTHER_KEY).unwrap(),
            None,
            "{NOTHING_APPLIED}"
        );
        let newest = database.app_runs(app, None, 1).unwrap().remove(0);
        assert_eq!(newest.status, RunStatus::Failed, "{FAILED}");
        assert_eq!(newest.outcome, Some(refusal.outcome()), "{FAILED}");
        assert_eq!(newest.effects.as_deref(), Some(EFFECTS));
    }

    #[test]
    fn a_revision_expected_of_a_missing_key_conflicts() {
        let (_temp, database, app) = installed();

        let outcome = run(
            &database,
            app,
            LIMIT,
            vec![put(KEY, VALUE, Expect::Revision(1))],
        );

        assert_eq!(
            outcome,
            FinishOutcome::Refused(StateRefusal::Conflict {
                key: KEY.to_owned(),
                expected: Expect::Revision(1),
                found: None,
            }),
            "{FAILED}"
        );
    }

    #[test]
    fn a_recreated_key_never_reuses_a_revision() {
        let (_temp, database, app) = installed();
        run(&database, app, LIMIT, vec![put(KEY, VALUE, Expect::Absent)]);
        let stale = database.app_state_get(app, KEY).unwrap().unwrap().revision;
        run(&database, app, LIMIT, vec![remove(KEY)]);
        run(&database, app, LIMIT, vec![put(KEY, VALUE, Expect::Absent)]);
        let recreated = database.app_state_get(app, KEY).unwrap().unwrap().revision;

        let outcome = run(
            &database,
            app,
            LIMIT,
            vec![put(KEY, OTHER_VALUE, Expect::Revision(stale))],
        );

        assert_eq!(
            outcome,
            FinishOutcome::Refused(StateRefusal::Conflict {
                key: KEY.to_owned(),
                expected: Expect::Revision(stale),
                found: Some(recreated),
            }),
            "{STALE_AFTER_RECREATE}"
        );
        assert_eq!(
            database.app_state_get(app, KEY).unwrap(),
            Some(entry(VALUE, recreated)),
            "{NOTHING_APPLIED}"
        );
    }

    #[test]
    fn writes_over_the_limit_apply_nothing() {
        let (_temp, database, app) = installed();
        let limit = entry_bytes(KEY, VALUE);
        run(&database, app, limit, vec![put(KEY, VALUE, Expect::Any)]);

        let outcome = run(
            &database,
            app,
            limit,
            vec![put(OTHER_KEY, VALUE, Expect::Any)],
        );

        assert_eq!(
            outcome,
            FinishOutcome::Refused(StateRefusal::OverLimit {
                would_use: limit + entry_bytes(OTHER_KEY, VALUE),
                limit,
            }),
            "{FAILED}"
        );
        assert_eq!(
            database.app_state_usage(app).unwrap(),
            limit,
            "{NOTHING_APPLIED}"
        );
        assert_eq!(
            database.app_state_get(app, OTHER_KEY).unwrap(),
            None,
            "{NOTHING_APPLIED}"
        );
    }

    #[test]
    fn deleting_reduces_usage_even_over_the_limit() {
        let (_temp, database, app) = installed();
        run(
            &database,
            app,
            LIMIT,
            vec![
                put(KEY, VALUE, Expect::Any),
                put(OTHER_KEY, OTHER_VALUE, Expect::Any),
            ],
        );

        let outcome = run(&database, app, 0, vec![remove(KEY)]);

        assert_eq!(outcome, FinishOutcome::Applied, "{APPLIED}");
        assert_eq!(
            database.app_state_usage(app).unwrap(),
            entry_bytes(OTHER_KEY, OTHER_VALUE)
        );
        assert_eq!(database.app_state_get(app, KEY).unwrap(), None, "{APPLIED}");
    }

    #[test_case("a%", &["a%1"] ; "percent")]
    #[test_case("a_", &["a_1"] ; "underscore")]
    #[test_case("", &["a%1", "a_1", "ab1", "b"] ; "empty")]
    #[test_case("a", &["a%1", "a_1", "ab1"] ; "plain")]
    fn listing_by_prefix_matches_literally(prefix: &str, expected: &[&str]) {
        let (_temp, database, app) = installed();
        let writes = ["a%1", "a_1", "ab1", "b"]
            .into_iter()
            .map(|key| put(key, VALUE, Expect::Any))
            .collect();
        run(&database, app, LIMIT, writes);

        let keys: Vec<_> = database
            .app_state_list(app, prefix, None, PAGE)
            .unwrap()
            .into_iter()
            .map(|(key, _)| key)
            .collect();

        assert_eq!(keys, expected, "{LITERAL_PREFIX}");
    }

    #[test]
    fn listing_pages_after_a_key() {
        let (_temp, database, app) = installed();
        let writes = ["k1", "k2", "k3", "l"]
            .into_iter()
            .map(|key| put(key, VALUE, Expect::Any))
            .collect();
        run(&database, app, LIMIT, writes);

        let page = database.app_state_list(app, "k", Some("k1"), PAGE).unwrap();

        assert_eq!(
            page,
            [
                ("k2".to_owned(), entry(VALUE, 2)),
                ("k3".to_owned(), entry(VALUE, 3))
            ]
        );
    }

    #[test_case("", None ; "empty")]
    #[test_case("ab", Some("ac") ; "ascii")]
    #[test_case("a\u{D7FF}", Some("a\u{E000}") ; "skips_surrogates")]
    #[test_case("a\u{10FFFF}", Some("b") ; "carries_past_the_last_char")]
    #[test_case("\u{10FFFF}", None ; "nothing_above")]
    fn prefix_successor_bounds_every_extension(prefix: &str, expected: Option<&str>) {
        assert_eq!(prefix_successor(prefix).as_deref(), expected);
    }

    #[test]
    fn uninstalling_removes_state_runs_and_bindings() {
        let (_temp, database, app) = installed();
        run(&database, app, LIMIT, vec![put(KEY, VALUE, Expect::Any)]);
        database.bind_app_role(app, &binding(ROLE, &[GET])).unwrap();

        database.uninstall_app(app).unwrap();

        assert_eq!(database.app_installation(NAME).unwrap(), None, "{CASCADE}");
        assert_eq!(database.app_state_get(app, KEY).unwrap(), None, "{CASCADE}");
        assert!(
            database.app_runs(app, None, PAGE).unwrap().is_empty(),
            "{CASCADE}"
        );
        assert!(database.app_bindings(app).unwrap().is_empty(), "{CASCADE}");
        let error = database.uninstall_app(app).unwrap_err();
        assert!(
            matches!(error, AppError::NotInstalled(id) if id == app),
            "{error}"
        );
    }

    #[test]
    fn a_ui_approval_is_replaced_and_goes_with_the_app() {
        let (_temp, database, app) = installed();
        assert_eq!(database.app_ui_approval(app, TOOL).unwrap(), None);
        database
            .approve_app_ui_tool(app, TOOL, FINGERPRINT)
            .unwrap();
        database
            .approve_app_ui_tool(app, TOOL, OTHER_FINGERPRINT)
            .unwrap();

        assert_eq!(
            database.app_ui_approval(app, TOOL).unwrap().as_deref(),
            Some(OTHER_FINGERPRINT)
        );
        database.uninstall_app(app).unwrap();
        assert_eq!(
            database.app_ui_approval(app, TOOL).unwrap(),
            None,
            "{CASCADE}"
        );
    }

    #[test]
    fn the_installation_tells_its_state_clock() {
        let (_temp, database, app) = installed();
        assert_eq!(
            database
                .app_installation(NAME)
                .unwrap()
                .unwrap()
                .state_clock,
            0
        );
        run(&database, app, LIMIT, vec![put(KEY, VALUE, Expect::Any)]);

        assert_eq!(
            database
                .app_installation(NAME)
                .unwrap()
                .unwrap()
                .state_clock,
            1
        );
    }

    fn binding(role: &str, methods: &[&str]) -> AppBinding {
        AppBinding {
            role: role.to_owned(),
            service: SERVICE.to_owned(),
            connection: CONNECTION.to_owned(),
            label: LABEL.to_owned(),
            identity: IDENTITY.to_owned(),
            methods: methods.iter().map(|method| (*method).to_owned()).collect(),
            revision: REVISION.to_owned(),
            granted_at: 0,
        }
    }

    #[test]
    fn setting_bindings_replaces_every_earlier_one() {
        let (_temp, database, app) = installed();
        database
            .bind_app_role(app, &binding(OTHER_ROLE, &[GET]))
            .unwrap();

        database
            .set_app_bindings(app, &[binding(ROLE, &[GET, POST])])
            .unwrap();

        let bindings = database.app_bindings(app).unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].role, ROLE);
        assert_eq!(bindings[0].methods, [GET, POST]);
        assert_eq!(bindings[0].identity, IDENTITY);
        assert!(bindings[0].granted_at > 0);
    }

    #[test]
    fn binding_a_role_for_a_revision_the_app_was_rebound_from_is_refused() {
        let (_temp, database, app) = installed();
        database
            .set_app_bindings(app, &[binding(ROLE, &[GET])])
            .unwrap();
        let stale = AppBinding {
            revision: OTHER_REVISION.to_owned(),
            connection: OTHER_CONNECTION.to_owned(),
            ..binding(OTHER_ROLE, &[GET, POST])
        };

        let error = database.bind_app_role(app, &stale).unwrap_err();

        assert!(
            matches!(&error, AppError::BoundElsewhere { bound, .. } if bound == REVISION),
            "{error}"
        );
        let bindings = database.app_bindings(app).unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].connection, CONNECTION);
    }

    #[test]
    fn finishing_twice_is_refused() {
        let (_temp, database, app) = installed();
        let run = begin(&database, app);
        database
            .finish_app_run(run, completed(Vec::new()), LIMIT)
            .unwrap();

        let error = database
            .finish_app_run(run, completed(vec![put(KEY, VALUE, Expect::Any)]), LIMIT)
            .unwrap_err();

        assert!(
            matches!(error, AppError::AlreadyFinished { run: id, status: RunStatus::Completed } if id == run),
            "{error}"
        );
        assert_eq!(
            database.app_state_get(app, KEY).unwrap(),
            None,
            "{NOTHING_APPLIED}"
        );
    }

    #[test]
    fn a_run_of_an_app_not_installed_is_refused() {
        let (_temp, database, app) = installed();
        database.uninstall_app(app).unwrap();

        let error = database
            .begin_app_run(RunStart {
                installation: app,
                revision: REVISION,
                tool: TOOL,
                principal: Principal::Session,
                principal_id: None,
                input_digest: None,
            })
            .unwrap_err();

        assert!(
            matches!(error, AppError::NotInstalled(id) if id == app),
            "{error}"
        );
    }

    #[test]
    fn a_run_never_finished_stays_started_and_changes_nothing() {
        let (temp, database, app) = installed();
        run(&database, app, LIMIT, vec![put(KEY, VALUE, Expect::Any)]);
        let unfinished = begin(&database, app);
        drop(database);

        let reopened = open(&temp);

        let newest = reopened.app_runs(app, None, 1).unwrap().remove(0);
        assert_eq!(
            (newest.id, newest.status),
            (unfinished, RunStatus::Started),
            "{UNFINISHED}"
        );
        assert_eq!(newest.finished_at, None, "{UNFINISHED}");
        assert_eq!(newest.principal_id.as_deref(), Some(TRIGGER));
        assert_eq!(newest.input_digest.as_deref(), Some(INPUT_DIGEST));
        assert_eq!(
            reopened.app_state_get(app, KEY).unwrap(),
            Some(entry(VALUE, 1)),
            "{UNFINISHED}"
        );
    }

    #[test]
    fn runs_list_newest_first_and_page_before_a_run() {
        let (_temp, database, app) = installed();
        let runs: Vec<_> = (0..3).map(|_| begin(&database, app)).collect();

        let newest: Vec<_> = database
            .app_runs(app, None, 2)
            .unwrap()
            .into_iter()
            .map(|record| record.id)
            .collect();
        let older: Vec<_> = database
            .app_runs(app, Some(runs[1]), PAGE)
            .unwrap()
            .into_iter()
            .map(|record| record.id)
            .collect();

        assert_eq!(newest, [runs[2], runs[1]], "{NEWEST_FIRST}");
        assert_eq!(older, [runs[0]], "{NEWEST_FIRST}");
    }
}
