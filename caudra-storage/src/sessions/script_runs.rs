//! Durable JavaScript runs: one row per run holding the start record it
//! replays from, plus the journal of host calls it made. A run belongs to a
//! session and goes with it through the schema's cascade; a call belongs to a
//! run the same way.
//!
//! A call is written when the script makes it, before anything dispatches it,
//! and settled once under the next delivery seq, so the journal on disk is
//! always one a resume can replay. Each owner keeps its newest finished runs.
//!
//! A run made for a tool call names it, and a finished one keeps the store
//! it ended on, so the next run of that conversation starts from it. A run
//! resumed after a crash owes its session a report, kept until delivered.

use std::fmt;
use std::io;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::StorageError;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::SessionId;
use crate::sessions::{SessionDatabase, SessionError, from_i64, id_from_row, to_i64};

/// Finished runs each owner keeps per session and surface. Running ones stay.
pub const MAX_FINISHED_SCRIPT_RUNS: usize = 100;
/// The journal bounds the runtime enforces, so a stored journal always loads.
pub const MAX_SCRIPT_CALLS: usize = 16_384;
pub const MAX_SCRIPT_JOURNAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 256;
const MAX_RESULT_BYTES: usize = 32 * 1024 * 1024;
/// The handle bound the runtime enforces.
pub const MAX_SCRIPT_HANDLE_BYTES: usize = 4 * 1024;
pub const SCRIPT_CALL_ALREADY_SETTLED: &str = "script call already settled";
pub const SCRIPT_CALL_ALREADY_STARTED: &str = "script call already started or settled";
pub const SCRIPT_CALL_SETTLED_AT_ISSUE: &str =
    "a script call must be issued before it starts or settles";
const RUN_COLUMNS: &str = "run_id, session_id, surface, owner, start, status, detail, created_at, \
     updated_at, tool_use_id";
const RUN_COLUMN_COUNT: usize = 10;
const CALL_COLUMNS: &str =
    "call_id, name, request, replay_safe, charged, handle, seq, ok, result, at_us, read";

macro_rules! surfaces {
    (v59) => {
        "'code', 'workflow', 'automation'"
    };
    (v70) => {
        "'code', 'automation'"
    };
    (current) => {
        "'code', 'hook'"
    };
}
pub(crate) use surfaces;

macro_rules! tables {
    ($surfaces:ident) => {
        concat!(
            r#"
CREATE TABLE IF NOT EXISTS script_runs (
    run_id     TEXT PRIMARY KEY,
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    surface    TEXT NOT NULL CHECK(surface IN ("#,
            $crate::script_runs::surfaces!($surfaces),
            r#")),
    owner      TEXT,
    start      TEXT NOT NULL CHECK(json_valid(start)),
    status     TEXT NOT NULL CHECK(status IN ('running', 'fulfilled', 'rejected', 'terminated', 'failed')),
    detail     TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    bytes      INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(run_id AS BLOB)) + coalesce(length(CAST(owner AS BLOB)), 0)
        + length(CAST(start AS BLOB)) + coalesce(length(CAST(detail AS BLOB)), 0)
    ) STORED
) STRICT;
CREATE INDEX IF NOT EXISTS script_runs_by_owner ON script_runs(session_id, surface, owner, updated_at);
CREATE TABLE IF NOT EXISTS script_calls (
    run_id      TEXT NOT NULL REFERENCES script_runs(run_id) ON DELETE CASCADE,
    call_id     INTEGER NOT NULL CHECK(call_id >= 0),
    name        TEXT NOT NULL,
    request     TEXT NOT NULL,
    replay_safe INTEGER NOT NULL CHECK(replay_safe IN (0, 1)),
    seq         INTEGER CHECK(seq >= 0),
    ok          INTEGER CHECK(ok IN (0, 1)),
    result      TEXT,
    at_us       INTEGER,
    bytes       INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(name AS BLOB)) + length(CAST(request AS BLOB))
        + coalesce(length(CAST(result AS BLOB)), 0)
    ) STORED,
    PRIMARY KEY(run_id, call_id),
    CHECK((seq IS NULL) = (ok IS NULL) AND (seq IS NULL) = (result IS NULL)
        AND (seq IS NULL) = (at_us IS NULL))
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS script_calls_by_seq ON script_calls(run_id, seq) WHERE seq IS NOT NULL;
"#
        )
    };
}
pub(crate) use tables;

/// Idempotent, because tests that replay older migrations keep the tables.
pub(crate) const TABLES: &str = tables!(current);
/// The surfaces schema 47 allowed, which schema 60 narrows.
pub(crate) const TABLES_V47: &str = tables!(v59);

macro_rules! store_columns {
    () => {
        "
ALTER TABLE script_runs ADD COLUMN tool_use_id TEXT;
ALTER TABLE script_runs ADD COLUMN end_store TEXT CHECK(end_store IS NULL OR json_valid(end_store));
"
    };
}
pub(crate) use store_columns;

/// Schema 48: the tool call a run serves and the store it ended on. Never
/// idempotent, so tests that seed an older schema strip it.
pub(crate) const STORE_COLUMNS: &str = store_columns!();

macro_rules! reports_table {
    () => {
        r#"
CREATE TABLE IF NOT EXISTS script_reports (
    run_id TEXT PRIMARY KEY REFERENCES script_runs(run_id) ON DELETE CASCADE,
    report TEXT
) STRICT, WITHOUT ROWID;
"#
    };
}
pub(crate) use reports_table;

/// Schema 51: the report a resumed run owes its session, from before the
/// resume starts until the session has it. `report` is `NULL` until the run's
/// report is written. Idempotent, as [`TABLES`] is.
pub(crate) const REPORTS_TABLE: &str = reports_table!();

/// Moves every run, call and report into fresh tables whose CHECK allows
/// `$surfaces`. The children are renamed first, so renaming `script_runs`
/// repoints their foreign keys at the old table rather than leaving them
/// without a parent.
macro_rules! rebuild_runs {
    ($surfaces:ident, $suffix:literal) => {
        concat!(
            "DROP INDEX script_calls_by_seq;\nDROP INDEX script_runs_by_owner;\n",
            "ALTER TABLE script_reports RENAME TO script_reports_",
            $suffix,
            ";\n",
            "ALTER TABLE script_calls RENAME TO script_calls_",
            $suffix,
            ";\n",
            "ALTER TABLE script_runs RENAME TO script_runs_",
            $suffix,
            ";\n",
            $crate::script_runs::tables!($surfaces),
            $crate::script_runs::store_columns!(),
            $crate::script_runs::reports_table!(),
            "
INSERT INTO script_runs (run_id, session_id, surface, owner, start, status, detail, created_at,
    updated_at, tool_use_id, end_store)
SELECT run_id, session_id, surface, owner, start, status, detail, created_at, updated_at,
    tool_use_id, end_store
FROM script_runs_",
            $suffix,
            ";
INSERT INTO script_calls (run_id, call_id, name, request, replay_safe, seq, ok, result, at_us)
SELECT run_id, call_id, name, request, replay_safe, seq, ok, result, at_us FROM script_calls_",
            $suffix,
            ";
INSERT INTO script_reports (run_id, report) SELECT run_id, report FROM script_reports_",
            $suffix,
            ";
DROP TABLE script_reports_",
            $suffix,
            ";
DROP TABLE script_calls_",
            $suffix,
            ";
DROP TABLE script_runs_",
            $suffix,
            ";
"
        )
    };
}
pub(crate) use rebuild_runs;

macro_rules! call_table {
    () => {
        r#"
CREATE TABLE script_calls (
    run_id      TEXT NOT NULL REFERENCES script_runs(run_id) ON DELETE CASCADE,
    call_id     INTEGER NOT NULL CHECK(call_id >= 0),
    name        TEXT NOT NULL,
    request     TEXT NOT NULL,
    replay_safe INTEGER NOT NULL CHECK(replay_safe IN (0, 1)),
    charged     INTEGER NOT NULL DEFAULT 0 CHECK(charged IN (0, 1)),
    handle      TEXT CHECK(handle IS NULL OR json_valid(handle)),
    read        TEXT CHECK(read IS NULL OR json_valid(read)),
    seq         INTEGER CHECK(seq >= 0),
    ok          INTEGER CHECK(ok IN (0, 1)),
    result      TEXT,
    at_us       INTEGER,
    bytes       INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(name AS BLOB)) + length(CAST(request AS BLOB))
        + coalesce(length(CAST(handle AS BLOB)), 0) + coalesce(length(CAST(read AS BLOB)), 0)
        + coalesce(length(CAST(result AS BLOB)), 0)
    ) STORED,
    PRIMARY KEY(run_id, call_id),
    CHECK((seq IS NULL) = (ok IS NULL) AND (seq IS NULL) = (result IS NULL)
        AND (seq IS NULL) = (at_us IS NULL))
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX script_calls_by_seq ON script_calls(run_id, seq) WHERE seq IS NOT NULL;
"#
    };
}

/// Schema 65: whether a call counts against its run's budget, the handle of a
/// durable call that started, and the references a settled call's run had
/// been shown by then beyond its start. The table is rebuilt because its stored
/// `bytes` must count the handle, and `ALTER TABLE` cannot change a generated
/// column. A fresh database runs this too, so both read back the same.
pub(crate) const CALL_STATE_COLUMNS: &str = concat!(
    r#"
DROP INDEX script_calls_by_seq;
ALTER TABLE script_calls RENAME TO script_calls_v63;
"#,
    call_table!(),
    r#"INSERT INTO script_calls (run_id, call_id, name, request, replay_safe, seq, ok, result, at_us)
SELECT run_id, call_id, name, request, replay_safe, seq, ok, result, at_us FROM script_calls_v63;
DROP TABLE script_calls_v63;
"#
);

/// Moves every run into a fresh `script_runs` whose CHECK allows `$surfaces`, keeping the calls
/// and reports of schema 65. The children are rebuilt beside it, because renaming the parent
/// repoints their foreign keys at the old table.
macro_rules! rebuild_surfaces {
    ($surfaces:ident, $suffix:literal) => {
        concat!(
            "DROP INDEX script_calls_by_seq;\nDROP INDEX script_runs_by_owner;\n",
            "ALTER TABLE script_reports RENAME TO script_reports_",
            $suffix,
            ";\nALTER TABLE script_calls RENAME TO script_calls_",
            $suffix,
            ";\nALTER TABLE script_runs RENAME TO script_runs_",
            $suffix,
            ";\n",
            $crate::script_runs::tables!($surfaces),
            $crate::script_runs::store_columns!(),
            $crate::script_runs::reports_table!(),
            "DROP INDEX script_calls_by_seq;\nDROP TABLE script_calls;\n",
            $crate::script_runs::call_table!(),
            "
INSERT INTO script_runs (run_id, session_id, surface, owner, start, status, detail, created_at,
    updated_at, tool_use_id, end_store)
SELECT run_id, session_id, surface, owner, start, status, detail, created_at, updated_at,
    tool_use_id, end_store
FROM script_runs_",
            $suffix,
            ";
INSERT INTO script_calls (run_id, call_id, name, request, replay_safe, charged, handle, read, seq,
    ok, result, at_us)
SELECT run_id, call_id, name, request, replay_safe, charged, handle, read, seq, ok, result, at_us
FROM script_calls_",
            $suffix,
            ";
INSERT INTO script_reports (run_id, report) SELECT run_id, report FROM script_reports_",
            $suffix,
            ";
DROP TABLE script_reports_",
            $suffix,
            ";
DROP TABLE script_calls_",
            $suffix,
            ";
DROP TABLE script_runs_",
            $suffix,
            ";
"
        )
    };
}
pub(crate) use {call_table, rebuild_surfaces};

/// Undoes [`STORE_COLUMNS`] for tests that seed a schema before 48.
#[cfg(test)]
pub(crate) const DROP_STORE_COLUMNS: &str = "
ALTER TABLE script_runs DROP COLUMN end_store;
ALTER TABLE script_runs DROP COLUMN tool_use_id;
";

/// Per-session script row bytes, as a scalar over the `sessions` alias.
pub(crate) const SESSION_SCRIPT_BYTES: &str = "coalesce((SELECT sum(bytes \
            + coalesce(length(CAST(tool_use_id AS BLOB)), 0) \
            + coalesce(length(CAST(end_store AS BLOB)), 0)) FROM script_runs \
        WHERE session_id = sessions.id), 0) \
     + coalesce((SELECT sum(calls.bytes) FROM script_calls AS calls \
        JOIN script_runs AS runs ON runs.run_id = calls.run_id \
        WHERE runs.session_id = sessions.id), 0)";

text_enum! {
    ScriptSurface as "script surface" {
        Code = "code",
        Hook = "hook",
    }
}

text_enum! {
    ScriptRunStatus as "script run status" {
        Running = "running",
        Fulfilled = "fulfilled",
        Rejected = "rejected",
        Terminated = "terminated",
        Failed = "failed",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRunStart {
    pub run_id: String,
    pub session_id: SessionId,
    pub surface: ScriptSurface,
    /// The hook the script runs for, if any.
    pub owner: Option<String>,
    /// The runtime's start record as JSON.
    pub start: String,
    /// The tool call the run serves, such as the `code` call whose snippet it runs.
    pub tool_use_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRunRow {
    pub run_id: String,
    pub session_id: SessionId,
    pub surface: ScriptSurface,
    pub owner: Option<String>,
    pub start: String,
    pub status: ScriptRunStatus,
    /// The result JSON, the rejection, or why the run ended.
    pub detail: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub tool_use_id: Option<String>,
}

/// How a run ended: its status, why, and the store it ended on when it keeps one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRunEnd<'a> {
    pub status: ScriptRunStatus,
    pub detail: Option<&'a str>,
    pub end_store: Option<&'a str>,
}

impl ScriptRunEnd<'_> {
    fn validate(&self) -> Result<(), SessionError> {
        if let Some(detail) = self.detail {
            SessionDatabase::validate_len("script run detail", detail.len(), MAX_RESULT_BYTES)?;
        }
        if let Some(end_store) = self.end_store {
            SessionDatabase::validate_len("script run store", end_store.len(), MAX_RESULT_BYTES)?;
            SessionDatabase::validate_payload_json("script run store", end_store)?;
        }
        Ok(())
    }
}

/// A report a finished run owes its session. `None` when the run ended before
/// its report was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedScriptReport {
    pub run: ScriptRunRow,
    pub report: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptCall {
    pub call_id: u32,
    pub name: String,
    pub request: String,
    pub replay_safe: bool,
    /// Whether the call counts against its run's budget.
    pub charged: bool,
    /// The JSON handle a durable call's start returned.
    pub handle: Option<String>,
    pub settlement: Option<ScriptSettlement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptSettlement {
    pub seq: u32,
    pub ok: bool,
    pub result: String,
    pub at_unix_micros: u64,
    /// The references the run's agent had been shown by the time the call
    /// settled that the run did not start with and no earlier call recorded.
    pub read: Vec<String>,
}

impl SessionDatabase {
    pub fn insert_script_run(&self, run: &ScriptRunStart) -> Result<(), SessionError> {
        bounded_identifier("script run id", &run.run_id)?;
        if let Some(owner) = &run.owner {
            bounded_identifier("script run owner", owner)?;
        }
        if let Some(tool_use_id) = &run.tool_use_id {
            bounded_identifier("script run tool use id", tool_use_id)?;
        }
        SessionDatabase::validate_payload_json("script run start", &run.start)?;
        self.connection().execute(
            "INSERT INTO script_runs (run_id, session_id, surface, owner, start, status, \
                 created_at, updated_at, tool_use_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'running', unixepoch(), unixepoch(), ?6)",
            params![
                run.run_id,
                run.session_id.as_bytes().as_slice(),
                run.surface.as_str(),
                run.owner,
                run.start,
                run.tool_use_id,
            ],
        )?;
        Ok(())
    }

    /// Journals calls a script just made in one commit. The caller dispatches
    /// none of them until this returns.
    pub fn issue_script_calls(
        &self,
        run_id: &str,
        calls: &[ScriptCall],
    ) -> Result<(), SessionError> {
        for call in calls {
            if call.settlement.is_some() || call.handle.is_some() {
                return Err(refused(
                    io::ErrorKind::InvalidInput,
                    SCRIPT_CALL_SETTLED_AT_ISSUE,
                ));
            }
            bounded_identifier("script call name", &call.name)?;
            bounded_identifier("script call request", &call.request)?;
        }
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        {
            let mut insert = transaction.prepare(
                "INSERT INTO script_calls (run_id, call_id, name, request, replay_safe, charged) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for call in calls {
                insert.execute(params![
                    run_id,
                    call.call_id,
                    call.name,
                    call.request,
                    call.replay_safe,
                    call.charged
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Records the handle a durable call's start returned, before the run
    /// waits on it. Only an issued call that has neither started nor settled
    /// takes one.
    pub fn start_script_call(
        &self,
        run_id: &str,
        call_id: u32,
        handle: &str,
    ) -> Result<(), SessionError> {
        SessionDatabase::validate_len("script call handle", handle.len(), MAX_SCRIPT_HANDLE_BYTES)?;
        SessionDatabase::validate_payload_json("script call handle", handle)?;
        let changed = self.connection().execute(
            "UPDATE script_calls SET handle = ?3 \
             WHERE run_id = ?1 AND call_id = ?2 AND seq IS NULL AND handle IS NULL",
            params![run_id, call_id, handle],
        )?;
        match changed {
            1 => Ok(()),
            _ => Err(self.unchanged_call(run_id, call_id, SCRIPT_CALL_ALREADY_STARTED)),
        }
    }

    /// Records one settlement before the run applies it.
    pub fn settle_script_call(
        &self,
        run_id: &str,
        call_id: u32,
        settlement: &ScriptSettlement,
    ) -> Result<(), SessionError> {
        SessionDatabase::validate_len(
            "script call result",
            settlement.result.len(),
            MAX_RESULT_BYTES,
        )?;
        let read = match settlement.read.is_empty() {
            true => None,
            false => Some(serde_json::to_string(&settlement.read).map_err(StorageError::from)?),
        };
        let changed = self.connection().execute(
            "UPDATE script_calls SET seq = ?3, ok = ?4, result = ?5, at_us = ?6, read = ?7 \
             WHERE run_id = ?1 AND call_id = ?2 AND seq IS NULL",
            params![
                run_id,
                call_id,
                settlement.seq,
                settlement.ok,
                settlement.result,
                to_i64(settlement.at_unix_micros, "script call time")?,
                read,
            ],
        )?;
        match changed {
            1 => Ok(()),
            _ => Err(self.unchanged_call(run_id, call_id, SCRIPT_CALL_ALREADY_SETTLED)),
        }
    }

    /// Why an update of call `call_id` changed nothing: `refusal` when the
    /// call exists, and not found otherwise.
    fn unchanged_call(&self, run_id: &str, call_id: u32, refusal: &'static str) -> SessionError {
        let exists = self
            .connection()
            .query_row(
                "SELECT 1 FROM script_calls WHERE run_id = ?1 AND call_id = ?2",
                params![run_id, call_id],
                |_| Ok(()),
            )
            .optional();
        match exists {
            Ok(Some(())) => refused(io::ErrorKind::AlreadyExists, refusal),
            Ok(None) => StorageError::NotFound(format!("script call {run_id}#{call_id}")).into(),
            Err(error) => error.into(),
        }
    }

    /// Records how a run ended, with the store it ended on when it keeps one,
    /// and prunes its owner's finished runs past [`MAX_FINISHED_SCRIPT_RUNS`].
    pub fn finish_script_run(
        &self,
        run_id: &str,
        status: ScriptRunStatus,
        detail: Option<&str>,
        end_store: Option<&str>,
    ) -> Result<(), SessionError> {
        let end = ScriptRunEnd {
            status,
            detail,
            end_store,
        };
        end.validate()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        finish_in(&transaction, run_id, &end)?;
        transaction.commit()?;
        Ok(())
    }

    /// Forgets a run and its journal, as a run that starts again under the same id does.
    pub fn delete_script_run(&self, run_id: &str) -> Result<(), SessionError> {
        self.connection()
            .execute("DELETE FROM script_runs WHERE run_id = ?1", params![run_id])?;
        Ok(())
    }

    pub fn load_script_run(&self, run_id: &str) -> Result<Option<ScriptRunRow>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT {RUN_COLUMNS} FROM script_runs WHERE run_id = ?1"
        ))?;
        let mut rows = statement.query(params![run_id])?;
        rows.next()?.map(read_run).transpose()
    }

    /// Runs of a session that have not finished, oldest first: the ones a
    /// restart may resume.
    pub fn running_script_runs(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<ScriptRunRow>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT {RUN_COLUMNS} FROM script_runs \
             WHERE session_id = ?1 AND status = 'running' ORDER BY created_at, rowid"
        ))?;
        statement
            .query_and_then(params![session_id.as_bytes().as_slice()], read_run)?
            .collect()
    }

    /// The store the newest finished `surface` run of `session_id` ended on,
    /// among the runs serving one of `tool_use_ids` that kept one. A run that
    /// ended on no store hands on the one before it. `None` when no such run
    /// is kept.
    pub fn newest_script_store(
        &self,
        session_id: SessionId,
        surface: ScriptSurface,
        tool_use_ids: &[String],
    ) -> Result<Option<String>, SessionError> {
        let ids = serde_json::to_string(tool_use_ids).map_err(StorageError::from)?;
        let store = self
            .connection()
            .query_row(
                "SELECT end_store FROM script_runs \
                 WHERE session_id = ?1 AND surface = ?2 AND status <> 'running' \
                     AND end_store IS NOT NULL \
                     AND tool_use_id IN (SELECT value FROM json_each(?3)) \
                 ORDER BY updated_at DESC, rowid DESC LIMIT 1",
                params![session_id.as_bytes().as_slice(), surface.as_str(), ids],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(store)
    }

    /// Records that run `run_id` owes its session a report, before the run
    /// that writes it starts, so a crash before the report is delivered
    /// leaves the debt for the next load.
    pub fn owe_script_report(&self, run_id: &str) -> Result<(), SessionError> {
        self.connection().execute(
            "INSERT OR IGNORE INTO script_reports (run_id) VALUES (?1)",
            params![run_id],
        )?;
        Ok(())
    }

    /// Keeps `report` as what run `run_id` owes its session and, when the run
    /// is still running, finishes it as [`Self::finish_script_run`] does, in
    /// one commit.
    pub fn finish_script_run_reporting(
        &self,
        run_id: &str,
        report: &str,
        unfinished: &ScriptRunEnd<'_>,
    ) -> Result<(), SessionError> {
        SessionDatabase::validate_len("script run report", report.len(), MAX_RESULT_BYTES)?;
        unfinished.validate()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let running = transaction
            .query_row(
                "SELECT status = 'running' FROM script_runs WHERE run_id = ?1",
                params![run_id],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .ok_or_else(|| StorageError::NotFound(format!("script run {run_id}")))?;
        if running {
            finish_in(&transaction, run_id, unfinished)?;
        }
        transaction.execute(
            "INSERT INTO script_reports (run_id, report) VALUES (?1, ?2) \
             ON CONFLICT(run_id) DO UPDATE SET report = excluded.report",
            params![run_id, report],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// The reports finished runs of `session_id` still owe it, oldest run
    /// first, each with its run.
    pub fn owed_script_reports(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<OwedScriptReport>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT {RUN_COLUMNS}, \
                 (SELECT report FROM script_reports AS owed WHERE owed.run_id = script_runs.run_id) \
             FROM script_runs \
             WHERE session_id = ?1 AND status <> 'running' \
                 AND run_id IN (SELECT run_id FROM script_reports) \
             ORDER BY created_at, rowid"
        ))?;
        statement
            .query_and_then(params![session_id.as_bytes().as_slice()], |row| {
                Ok(OwedScriptReport {
                    run: read_run(row)?,
                    report: row.get(RUN_COLUMN_COUNT)?,
                })
            })?
            .collect()
    }

    /// Settles the report run `run_id` owed once its session has it.
    pub fn delivered_script_report(&self, run_id: &str) -> Result<(), SessionError> {
        self.connection().execute(
            "DELETE FROM script_reports WHERE run_id = ?1",
            params![run_id],
        )?;
        Ok(())
    }

    /// The journal of one run in call order. A journal past the runtime's
    /// bounds is refused whole, because a partial journal replays as a
    /// different run.
    pub fn load_script_calls(&self, run_id: &str) -> Result<Vec<ScriptCall>, SessionError> {
        let transaction = self.connection().unchecked_transaction()?;
        let (count, bytes) = transaction.query_row(
            "SELECT count(*), coalesce(sum(bytes), 0) FROM script_calls WHERE run_id = ?1",
            params![run_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        bounded_count("script call rows", count, MAX_SCRIPT_CALLS)?;
        bounded_count("script call bytes", bytes, MAX_SCRIPT_JOURNAL_BYTES)?;
        let calls = transaction
            .prepare(&format!(
                "SELECT {CALL_COLUMNS} FROM script_calls WHERE run_id = ?1 ORDER BY call_id"
            ))?
            .query_and_then(params![run_id], read_call)?
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit()?;
        Ok(calls)
    }
}

/// What a trim does to a session's script runs: they go, journals and all,
/// since a trimmed session never resumes one.
pub(crate) fn trim_script_runs(
    connection: &Connection,
    session_id: SessionId,
) -> Result<(), SessionError> {
    connection.execute(
        "DELETE FROM script_runs WHERE session_id = ?1",
        params![session_id.as_bytes().as_slice()],
    )?;
    Ok(())
}

/// Records how run `run_id` ended and prunes its owner's finished runs past
/// [`MAX_FINISHED_SCRIPT_RUNS`], inside the caller's transaction.
fn finish_in(
    transaction: &Transaction<'_>,
    run_id: &str,
    end: &ScriptRunEnd<'_>,
) -> Result<(), SessionError> {
    let (session_id, surface, owner) = transaction
        .query_row(
            "UPDATE script_runs SET status = ?2, detail = ?3, end_store = ?4, \
                 updated_at = unixepoch() \
             WHERE run_id = ?1 RETURNING session_id, surface, owner",
            params![run_id, end.status.as_str(), end.detail, end.end_store],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound(format!("script run {run_id}")))?;
    transaction.execute(
        "DELETE FROM script_runs WHERE run_id IN ( \
             SELECT run_id FROM script_runs \
             WHERE session_id = ?1 AND surface = ?2 AND owner IS ?3 AND status <> 'running' \
             ORDER BY updated_at DESC, rowid DESC LIMIT -1 OFFSET ?4)",
        params![
            session_id,
            surface,
            owner,
            to_i64(MAX_FINISHED_SCRIPT_RUNS, "script run retention")?
        ],
    )?;
    Ok(())
}

fn bounded_identifier(kind: &'static str, value: &str) -> Result<(), SessionError> {
    SessionDatabase::validate_len(kind, value.len(), MAX_IDENTIFIER_BYTES)
}

fn bounded_count(kind: &'static str, actual: i64, maximum: usize) -> Result<(), SessionError> {
    SessionDatabase::validate_len(kind, usize::try_from(actual).unwrap_or(usize::MAX), maximum)
}

fn refused(kind: io::ErrorKind, message: &'static str) -> SessionError {
    StorageError::Io(io::Error::new(kind, message)).into()
}

fn read_run(row: &Row<'_>) -> Result<ScriptRunRow, SessionError> {
    Ok(ScriptRunRow {
        run_id: row.get(0)?,
        session_id: id_from_row(row, 1)?,
        surface: parse_column(row, 2, "script_runs.surface")?,
        owner: row.get(3)?,
        start: row.get(4)?,
        status: parse_column(row, 5, "script_runs.status")?,
        detail: row.get(6)?,
        created_at: from_i64(row.get(7)?, "script_runs.created_at")?,
        updated_at: from_i64(row.get(8)?, "script_runs.updated_at")?,
        tool_use_id: row.get(9)?,
    })
}

fn read_call(row: &Row<'_>) -> Result<ScriptCall, SessionError> {
    let seq: Option<u32> = row.get(6)?;
    let settlement = match seq {
        None => None,
        Some(seq) => Some(ScriptSettlement {
            seq,
            ok: row.get(7)?,
            result: row.get(8)?,
            at_unix_micros: from_i64(row.get(9)?, "script_calls.at_us")?,
            read: row
                .get::<_, Option<String>>(10)?
                .map(|read| serde_json::from_str(&read).map_err(StorageError::from))
                .transpose()?
                .unwrap_or_default(),
        }),
    };
    Ok(ScriptCall {
        call_id: row.get(0)?,
        name: row.get(1)?,
        request: row.get(2)?,
        replay_safe: row.get(3)?,
        charged: row.get(4)?,
        handle: row.get(5)?,
        settlement,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::sessions::{Session, SessionLease};

    const CWD: &str = "/project";
    const MODEL: &str = "test/model";
    const RUN_ID: &str = "run-1";
    const OTHER_RUN_ID: &str = "run-2";
    const OWNER: &str = "hook-1";
    const OTHER_OWNER: &str = "hook-2";
    const OLDEST_SEEDED: &str = "seeded-0";
    const NEXT_SEEDED: &str = "seeded-1";
    const START: &str = r#"{"seed":1}"#;
    const NAME: &str = "fetch";
    const REQUEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const RESULT: &str = r#"{"status":200}"#;
    const AT_UNIX_MICROS: u64 = 1_767_225_600_000_000;
    const RESULT_DETAIL: &str = "\"done\"";
    const CASCADE: &str = "script rows must go with their session";
    const RETENTION: &str =
        "an owner keeps its newest finished runs and every running one, and no other owner's";
    const OLDER_USE: &str = "toolu_older";
    const NEWER_USE: &str = "toolu_newer";
    const DROPPED_USE: &str = "toolu_dropped";
    const RUNNING_USE: &str = "toolu_running";
    const OLDER_STORE: &str = r#"{"a":1}"#;
    const NEWER_STORE: &str = r#"{"a":2}"#;
    const DROPPED_STORE: &str = r#"{"a":3}"#;
    const REPORT: &str = "the resumed run returned 1";
    const OWED_WHILE_RUNNING: &str = "a running run's report is not listed yet";
    const HANDLE: &str = r#"{"commission":"c-1"}"#;
    const READ_MARK: &str = "messaging.commission";
    const OTHER_READ_MARK: &str = "messaging.publish";

    type TestSession = Session<Value, Value, Value>;

    fn open() -> (TempDir, StateDir, SessionDatabase, SessionId) {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        (temp, state_dir, database, session.id)
    }

    fn run(session_id: SessionId, run_id: &str, owner: Option<&str>) -> ScriptRunStart {
        ScriptRunStart {
            run_id: run_id.to_owned(),
            session_id,
            surface: ScriptSurface::Code,
            owner: owner.map(str::to_owned),
            start: START.to_owned(),
            tool_use_id: None,
        }
    }

    fn call(call_id: u32) -> ScriptCall {
        ScriptCall {
            call_id,
            name: NAME.to_owned(),
            request: REQUEST.to_owned(),
            replay_safe: call_id.is_multiple_of(2),
            charged: !call_id.is_multiple_of(3),
            handle: None,
            settlement: None,
        }
    }

    fn settlement(seq: u32) -> ScriptSettlement {
        ScriptSettlement {
            seq,
            ok: true,
            result: RESULT.to_owned(),
            at_unix_micros: AT_UNIX_MICROS,
            read: Vec::new(),
        }
    }

    fn io_kind(error: &SessionError) -> Option<io::ErrorKind> {
        match error {
            SessionError::Storage(StorageError::Io(error)) => Some(error.kind()),
            _ => None,
        }
    }

    #[test_case(&[] ; "marking_nothing_read")]
    #[test_case(&[READ_MARK, OTHER_READ_MARK] ; "marking_references_read")]
    fn a_journal_loads_as_it_was_issued_and_settled(read: &[&str]) {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database
            .issue_script_calls(RUN_ID, &[call(0), call(1)])
            .unwrap();
        let settlement = ScriptSettlement {
            read: read.iter().map(|&mark| mark.to_owned()).collect(),
            ..settlement(0)
        };
        database.settle_script_call(RUN_ID, 1, &settlement).unwrap();

        let mut settled = call(1);
        settled.settlement = Some(settlement);
        assert_eq!(
            database.load_script_calls(RUN_ID).unwrap(),
            [call(0), settled]
        );
        let stored = database.load_script_run(RUN_ID).unwrap().unwrap();
        assert_eq!(stored.status, ScriptRunStatus::Running);
        assert_eq!(stored.start, START);
        assert_eq!(database.running_script_runs(session_id).unwrap(), [stored]);
    }

    #[test]
    fn a_started_call_keeps_its_handle_and_charge_through_its_settlement() {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database
            .issue_script_calls(RUN_ID, &[call(0), call(1)])
            .unwrap();
        let before = database.session_facts(None).unwrap()[0].logical_bytes;
        database.start_script_call(RUN_ID, 0, HANDLE).unwrap();
        database.start_script_call(RUN_ID, 1, HANDLE).unwrap();
        database
            .settle_script_call(RUN_ID, 1, &settlement(0))
            .unwrap();

        let started = ScriptCall {
            handle: Some(HANDLE.to_owned()),
            ..call(0)
        };
        let settled = ScriptCall {
            handle: Some(HANDLE.to_owned()),
            settlement: Some(settlement(0)),
            ..call(1)
        };
        assert_eq!(
            database.load_script_calls(RUN_ID).unwrap(),
            [started, settled]
        );
        let after = database.session_facts(None).unwrap()[0].logical_bytes;
        assert_eq!(after - before, (2 * HANDLE.len() + RESULT.len()) as u64);
    }

    #[test_case(0, Some(io::ErrorKind::AlreadyExists); "started_twice")]
    #[test_case(1, Some(io::ErrorKind::AlreadyExists); "already_settled")]
    #[test_case(7, None; "unknown_call")]
    fn a_call_starts_once_before_it_settles(call_id: u32, kind: Option<io::ErrorKind>) {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database
            .issue_script_calls(RUN_ID, &[call(0), call(1)])
            .unwrap();
        database.start_script_call(RUN_ID, 0, HANDLE).unwrap();
        database
            .settle_script_call(RUN_ID, 1, &settlement(0))
            .unwrap();
        let error = database
            .start_script_call(RUN_ID, call_id, HANDLE)
            .unwrap_err();
        assert_eq!(io_kind(&error), kind);
        if kind.is_none() {
            assert!(matches!(
                error,
                SessionError::Storage(StorageError::NotFound(_))
            ));
        }
    }

    #[test_case(&format!("\"{}\"", "x".repeat(MAX_SCRIPT_HANDLE_BYTES)); "past_the_bound")]
    #[test_case("{"; "not_json")]
    fn a_handle_that_could_not_load_is_refused(handle: &str) {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database.issue_script_calls(RUN_ID, &[call(0)]).unwrap();
        assert!(database.start_script_call(RUN_ID, 0, handle).is_err());
        assert_eq!(database.load_script_calls(RUN_ID).unwrap(), [call(0)]);
    }

    #[test_case(0, 1, Some(io::ErrorKind::AlreadyExists); "settled_twice")]
    #[test_case(7, 1, None; "unknown_call")]
    fn a_call_settles_once(call_id: u32, seq: u32, kind: Option<io::ErrorKind>) {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database.issue_script_calls(RUN_ID, &[call(0)]).unwrap();
        database
            .settle_script_call(RUN_ID, 0, &settlement(0))
            .unwrap();
        let error = database
            .settle_script_call(RUN_ID, call_id, &settlement(seq))
            .unwrap_err();
        assert_eq!(io_kind(&error), kind);
        if kind.is_none() {
            assert!(matches!(
                error,
                SessionError::Storage(StorageError::NotFound(_))
            ));
        }
    }

    #[test]
    fn two_calls_cannot_share_a_delivery_seq() {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database
            .issue_script_calls(RUN_ID, &[call(0), call(1)])
            .unwrap();
        database
            .settle_script_call(RUN_ID, 0, &settlement(0))
            .unwrap();
        assert!(matches!(
            database.settle_script_call(RUN_ID, 1, &settlement(0)),
            Err(SessionError::Sqlite(_))
        ));
    }

    #[test]
    fn a_settled_call_cannot_be_issued() {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        let mut settled = call(0);
        settled.settlement = Some(settlement(0));
        let error = database.issue_script_calls(RUN_ID, &[settled]).unwrap_err();
        assert_eq!(io_kind(&error), Some(io::ErrorKind::InvalidInput));
        assert!(database.load_script_calls(RUN_ID).unwrap().is_empty());
    }

    #[test]
    fn retention_keeps_the_newest_finished_runs_per_owner_and_every_running_one() {
        let (_temp, _state, database, session_id) = open();
        database
            .connection()
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?2) \
                 INSERT INTO script_runs (run_id, session_id, surface, owner, start, status, \
                     created_at, updated_at) \
                 SELECT 'seeded-' || i, ?1, 'code', ?3, ?4, 'fulfilled', 0, 0 FROM n",
                params![
                    session_id.as_bytes().as_slice(),
                    to_i64(MAX_FINISHED_SCRIPT_RUNS, "seeded runs").unwrap(),
                    OWNER,
                    START
                ],
            )
            .unwrap();
        database
            .issue_script_calls(OLDEST_SEEDED, &[call(0)])
            .unwrap();
        database
            .insert_script_run(&run(session_id, OTHER_RUN_ID, Some(OWNER)))
            .unwrap();
        database
            .insert_script_run(&run(session_id, RUN_ID, Some(OWNER)))
            .unwrap();
        database
            .insert_script_run(&run(session_id, OTHER_OWNER, Some(OTHER_OWNER)))
            .unwrap();
        database
            .finish_script_run(OTHER_OWNER, ScriptRunStatus::Fulfilled, None, None)
            .unwrap();

        database
            .finish_script_run(
                RUN_ID,
                ScriptRunStatus::Fulfilled,
                Some(RESULT_DETAIL),
                None,
            )
            .unwrap();

        let kept = |run_id: &str| database.load_script_run(run_id).unwrap().is_some();
        assert!(!kept(OLDEST_SEEDED), "{RETENTION}");
        assert!(
            database
                .load_script_calls(OLDEST_SEEDED)
                .unwrap()
                .is_empty(),
            "{RETENTION}"
        );
        assert!(kept(NEXT_SEEDED), "{RETENTION}");
        assert!(kept(OTHER_RUN_ID), "{RETENTION}");
        assert!(kept(OTHER_OWNER), "{RETENTION}");
        let finished = database.load_script_run(RUN_ID).unwrap().unwrap();
        assert_eq!(
            (finished.status, finished.detail.as_deref()),
            (ScriptRunStatus::Fulfilled, Some(RESULT_DETAIL))
        );
    }

    fn finished_code_run(
        database: &SessionDatabase,
        session_id: SessionId,
        tool_use_id: &str,
        end_store: Option<&str>,
    ) {
        database
            .insert_script_run(&ScriptRunStart {
                tool_use_id: Some(tool_use_id.to_owned()),
                ..run(session_id, tool_use_id, None)
            })
            .unwrap();
        database
            .finish_script_run(tool_use_id, ScriptRunStatus::Fulfilled, None, end_store)
            .unwrap();
    }

    #[test_case(&[OLDER_USE, NEWER_USE], Some(NEWER_STORE); "the_newest_live_run")]
    #[test_case(&[OLDER_USE], Some(OLDER_STORE); "a_later_run_dropped_from_the_conversation")]
    #[test_case(&[RUNNING_USE], None; "a_running_run_has_no_store_yet")]
    #[test_case(&[], None; "no_live_run")]
    fn the_newest_store_comes_from_a_finished_run_still_in_the_conversation(
        live: &[&str],
        expected: Option<&str>,
    ) {
        let (_temp, _state, database, session_id) = open();
        finished_code_run(&database, session_id, OLDER_USE, Some(OLDER_STORE));
        finished_code_run(&database, session_id, NEWER_USE, Some(NEWER_STORE));
        finished_code_run(&database, session_id, DROPPED_USE, Some(DROPPED_STORE));
        database
            .insert_script_run(&ScriptRunStart {
                tool_use_id: Some(RUNNING_USE.to_owned()),
                ..run(session_id, RUNNING_USE, None)
            })
            .unwrap();
        let live: Vec<String> = live.iter().map(|id| (*id).to_owned()).collect();
        assert_eq!(
            database
                .newest_script_store(session_id, ScriptSurface::Code, &live)
                .unwrap()
                .as_deref(),
            expected
        );
        assert_eq!(
            database
                .newest_script_store(session_id, ScriptSurface::Hook, &live)
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_run_that_kept_no_store_hands_on_the_one_before() {
        let (_temp, _state, database, session_id) = open();
        finished_code_run(&database, session_id, OLDER_USE, Some(OLDER_STORE));
        finished_code_run(&database, session_id, NEWER_USE, None);
        let live = [OLDER_USE.to_owned(), NEWER_USE.to_owned()];
        assert_eq!(
            database
                .newest_script_store(session_id, ScriptSurface::Code, &live)
                .unwrap()
                .as_deref(),
            Some(OLDER_STORE)
        );
    }

    fn owed(database: &SessionDatabase, session_id: SessionId) -> Vec<(String, Option<String>)> {
        database
            .owed_script_reports(session_id)
            .unwrap()
            .into_iter()
            .map(|owed| (owed.run.run_id, owed.report))
            .collect()
    }

    /// A report is owed from before its run resumes until it is delivered, and listed only once
    /// the run has finished, with or without the report written.
    #[test_case(Some(REPORT); "written_with_the_ending")]
    #[test_case(None; "the_run_ended_before_its_report")]
    fn a_finished_run_owes_its_report_until_it_is_delivered(report: Option<&str>) {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database.owe_script_report(RUN_ID).unwrap();
        assert!(
            owed(&database, session_id).is_empty(),
            "{OWED_WHILE_RUNNING}"
        );
        let end = ScriptRunEnd {
            status: ScriptRunStatus::Terminated,
            detail: Some(RESULT_DETAIL),
            end_store: Some(OLDER_STORE),
        };
        match report {
            Some(report) => database
                .finish_script_run_reporting(RUN_ID, report, &end)
                .unwrap(),
            None => database
                .finish_script_run(RUN_ID, ScriptRunStatus::Fulfilled, None, None)
                .unwrap(),
        }

        assert_eq!(
            owed(&database, session_id),
            [(RUN_ID.to_owned(), report.map(str::to_owned))]
        );
        let row = database.load_script_run(RUN_ID).unwrap().unwrap();
        let expected_status = match report {
            Some(_) => ScriptRunStatus::Terminated,
            None => ScriptRunStatus::Fulfilled,
        };
        assert_eq!(row.status, expected_status);
        database.delivered_script_report(RUN_ID).unwrap();
        assert!(owed(&database, session_id).is_empty());
    }

    #[test]
    fn a_report_keeps_the_ending_a_finished_run_already_has() {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database
            .finish_script_run(
                RUN_ID,
                ScriptRunStatus::Fulfilled,
                Some(RESULT_DETAIL),
                None,
            )
            .unwrap();
        let end = ScriptRunEnd {
            status: ScriptRunStatus::Terminated,
            detail: None,
            end_store: None,
        };
        database
            .finish_script_run_reporting(RUN_ID, REPORT, &end)
            .unwrap();
        let row = database.load_script_run(RUN_ID).unwrap().unwrap();
        assert_eq!(
            (row.status, row.detail.as_deref()),
            (ScriptRunStatus::Fulfilled, Some(RESULT_DETAIL))
        );
        assert_eq!(
            owed(&database, session_id),
            [(RUN_ID.to_owned(), Some(REPORT.to_owned()))]
        );
    }

    #[test]
    fn an_end_store_that_is_not_json_is_refused() {
        let (_temp, _state, database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        assert!(
            database
                .finish_script_run(RUN_ID, ScriptRunStatus::Fulfilled, None, Some("{"))
                .is_err()
        );
    }

    #[test]
    fn script_rows_go_with_their_session_and_count_toward_its_size() {
        let (_temp, _state, mut database, session_id) = open();
        let before = database.session_facts(None).unwrap()[0].logical_bytes;
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database.issue_script_calls(RUN_ID, &[call(0)]).unwrap();
        let after = database.session_facts(None).unwrap()[0].logical_bytes;
        assert_eq!(
            after - before,
            (RUN_ID.len() + START.len() + NAME.len() + REQUEST.len()) as u64
        );
        finished_code_run(&database, session_id, NEWER_USE, Some(NEWER_STORE));
        let finished = database.session_facts(None).unwrap()[0].logical_bytes;
        assert_eq!(
            finished - after,
            (2 * NEWER_USE.len() + START.len() + NEWER_STORE.len()) as u64
        );

        database.delete(session_id, None).unwrap();

        assert!(
            database.load_script_run(RUN_ID).unwrap().is_none(),
            "{CASCADE}"
        );
        assert!(
            database.load_script_calls(RUN_ID).unwrap().is_empty(),
            "{CASCADE}"
        );
    }

    #[test]
    fn trim_drops_every_script_run_of_the_session() {
        let (_temp, state_dir, mut database, session_id) = open();
        database
            .insert_script_run(&run(session_id, RUN_ID, None))
            .unwrap();
        database.issue_script_calls(RUN_ID, &[call(0)]).unwrap();
        let lease = SessionLease::acquire(&state_dir, session_id).unwrap();

        database.trim(&lease).unwrap();

        assert!(database.load_script_run(RUN_ID).unwrap().is_none());
        assert!(database.load_script_calls(RUN_ID).unwrap().is_empty());
    }
}
