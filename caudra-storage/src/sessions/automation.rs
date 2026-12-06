//! The automation tables schema 21 created and schema 70 replaced with the hook tables. Their SQL
//! stays for the migrations that built them and for tests that downgrade past schema 70.

#[cfg(test)]
use std::path::PathBuf;

#[cfg(test)]
use crate::StateDir;
#[cfg(test)]
use crate::id::SessionId;
#[cfg(test)]
use crate::sessions::SESSIONS_DIR;

/// Where a session kept its session-scope automation scripts. Deleting the session still removes it.
pub(crate) const SESSION_AUTOMATIONS_DIR: &str = "automations";

macro_rules! binding_scopes {
    (v36) => {
        "'user', 'project'"
    };
    (v44) => {
        "'user', 'project', 'bundled'"
    };
    (current) => {
        "'user', 'project', 'bundled', 'session'"
    };
}
pub(crate) use binding_scopes;

macro_rules! bindings_table {
    ($scopes:ident) => {
        concat!(
            r#"
CREATE TABLE automation_bindings (
    session_id       BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    automation       TEXT NOT NULL,
    scope            TEXT NOT NULL CHECK(scope IN ("#,
            $crate::automation::binding_scopes!($scopes),
            r#")),
    origin           TEXT NOT NULL CHECK(origin IN ('cli', 'profile', 'manual', 'always', 'sdk')),
    armed            INTEGER NOT NULL CHECK(armed IN (0, 1)),
    args_digest      TEXT,
    state_revision   INTEGER NOT NULL DEFAULT 0 CHECK(state_revision >= 0),
    state_writer     TEXT,
    state_digest     TEXT,
    state_written_ms INTEGER,
    created_ms       INTEGER NOT NULL,
    updated_ms       INTEGER NOT NULL,
    bytes            INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(automation AS BLOB)) + coalesce(length(CAST(args_digest AS BLOB)), 0)
        + coalesce(length(CAST(state_writer AS BLOB)), 0) + coalesce(length(CAST(state_digest AS BLOB)), 0)
        + length(CAST(args AS BLOB)) + length(CAST(state AS BLOB)) + length(CAST(limiter AS BLOB))
        + length(CAST(schedule AS BLOB)) + length(CAST(work_cursor AS BLOB))
    ) STORED,
    args             TEXT NOT NULL CHECK(json_valid(args)),
    state            TEXT NOT NULL CHECK(json_valid(state)),
    limiter          TEXT NOT NULL CHECK(json_valid(limiter)),
    schedule         TEXT NOT NULL CHECK(json_valid(schedule)),
    work_cursor      TEXT NOT NULL CHECK(json_valid(work_cursor)),
    PRIMARY KEY(session_id, automation)
) STRICT;
"#
        )
    };
}
pub(crate) use bindings_table;

/// Moves every binding out of `$previous` into a fresh `automation_bindings`
/// whose CHECK allows `$scopes`, since a CHECK cannot change in place. The
/// generated `bytes` is recomputed by the insert.
macro_rules! rebuild_bindings {
    ($scopes:ident, $previous:literal) => {
        concat!(
            "\nALTER TABLE automation_bindings RENAME TO ",
            $previous,
            ";\n",
            $crate::automation::bindings_table!($scopes),
            r#"
INSERT INTO automation_bindings (
    session_id, automation, scope, origin, armed, args_digest, state_revision, state_writer,
    state_digest, state_written_ms, created_ms, updated_ms, args, state, limiter, schedule,
    work_cursor
)
SELECT session_id, automation, scope, origin, armed, args_digest, state_revision, state_writer,
    state_digest, state_written_ms, created_ms, updated_ms, args, state, limiter, schedule,
    work_cursor
FROM "#,
            $previous,
            ";\n\nDROP TABLE ",
            $previous,
            ";\n"
        )
    };
}
#[cfg(test)]
pub(crate) use rebuild_bindings;

macro_rules! trigger_kinds {
    (v57) => {
        "'armed', 'idle', 'needs_input', 'goal_finished', 'message_received', 'work_finished', 'workflow_finished', 'schedule'"
    };
    (v59) => {
        concat!($crate::automation::trigger_kinds!(v57), ", 'commission_finished'")
    };
    (current) => {
        "'armed', 'idle', 'needs_input', 'goal_finished', 'message_received', 'work_finished', 'schedule', 'commission_finished'"
    };
}
pub(crate) use trigger_kinds;

macro_rules! tables {
    ($scopes:ident, $triggers:ident, $actions:ident) => {
        concat!(
            $crate::automation::bindings_table!($scopes),
            r#"
CREATE TABLE automation_sources (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    digest     TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    bytes      INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(digest AS BLOB)) + length(CAST(source AS BLOB))
    ) STORED,
    source     TEXT NOT NULL,
    PRIMARY KEY(session_id, digest)
) STRICT;
"#,
            $crate::automation::firings_table!($triggers),
            $crate::automation::actions_table!($actions)
        )
    };
}
#[cfg(test)]
pub(crate) use tables;

macro_rules! firings_table {
    ($triggers:ident) => {
        concat!(
            r#"
CREATE TABLE automation_firings (
    fire_id           TEXT PRIMARY KEY,
    session_id        BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    automation        TEXT NOT NULL,
    digest            TEXT NOT NULL,
    trigger_kind      TEXT NOT NULL CHECK(trigger_kind IN ("#,
            $crate::automation::trigger_kinds!($triggers),
            r#")),
    trigger_index     INTEGER NOT NULL CHECK(trigger_index >= 0),
    event_key         TEXT,
    consumed          INTEGER NOT NULL CHECK(consumed IN (0, 1)),
    status            TEXT NOT NULL CHECK(status IN ('queued', 'deferred', 'running', 'completed', 'skipped', 'released', 'failed', 'rate_limited', 'cancelled', 'paused', 'dropped', 'interrupted')),
    reason            TEXT,
    error_kind        TEXT,
    error_message     TEXT,
    error_line        INTEGER,
    error_column      INTEGER,
    repeats           INTEGER NOT NULL DEFAULT 1 CHECK(repeats >= 1),
    attempts          INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    operations        INTEGER NOT NULL DEFAULT 0 CHECK(operations >= 0),
    state_outcome     TEXT CHECK(state_outcome IN ('committed', 'conflict')),
    event_cut         INTEGER NOT NULL CHECK(event_cut IN (0, 1)),
    patch_cut         INTEGER NOT NULL DEFAULT 0 CHECK(patch_cut IN (0, 1)),
    queued_ms         INTEGER NOT NULL,
    deferred_until_ms INTEGER,
    started_ms        INTEGER,
    finished_ms       INTEGER,
    bytes             INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(fire_id AS BLOB)) + length(CAST(automation AS BLOB)) + length(CAST(digest AS BLOB))
        + coalesce(length(CAST(event_key AS BLOB)), 0) + coalesce(length(CAST(reason AS BLOB)), 0)
        + coalesce(length(CAST(error_kind AS BLOB)), 0) + coalesce(length(CAST(error_message AS BLOB)), 0)
        + length(CAST(event AS BLOB)) + coalesce(length(CAST(state_patch AS BLOB)), 0)
    ) STORED,
    event             TEXT NOT NULL CHECK(json_valid(event)),
    state_patch       TEXT CHECK(state_patch IS NULL OR json_valid(state_patch))
) STRICT;

CREATE INDEX automation_firings_by_automation ON automation_firings(session_id, automation, queued_ms);
CREATE INDEX automation_firings_pending ON automation_firings(session_id, queued_ms)
    WHERE status IN ('queued', 'deferred', 'running');
"#
        )
    };
}
pub(crate) use firings_table;

macro_rules! action_kinds {
    (v44) => {
        "'message', 'set_goal', 'notify', 'http', 'reply', 'send', 'publish', 'broadcast', 'start_workflow', 'pause', 'log'"
    };
    (v59) => {
        concat!($crate::automation::action_kinds!(v44), ", 'done'")
    };
    (current) => {
        "'message', 'set_goal', 'notify', 'http', 'reply', 'send', 'publish', 'broadcast', 'pause', 'log', 'done'"
    };
}
pub(crate) use action_kinds;

macro_rules! actions_table {
    ($kinds:ident) => {
        concat!(r#"
CREATE TABLE automation_actions (
    fire_id       TEXT NOT NULL REFERENCES automation_firings(fire_id) ON DELETE CASCADE,
    seq           INTEGER NOT NULL CHECK(seq >= 0),
    kind          TEXT NOT NULL CHECK(kind IN ("#,
            $crate::automation::action_kinds!($kinds),
            r#")),
    source_line   INTEGER,
    source_column INTEGER,
    request_hash  TEXT NOT NULL,
    request_cut   INTEGER NOT NULL CHECK(request_cut IN (0, 1)),
    status        TEXT NOT NULL CHECK(status IN ('running', 'done', 'failed', 'refused', 'queued', 'delivered', 'deduplicated', 'dropped', 'expired', 'interrupted')),
    result_cut    INTEGER NOT NULL DEFAULT 0 CHECK(result_cut IN (0, 1)),
    error         TEXT,
    target        TEXT,
    delivery      TEXT CHECK(delivery IN ('next', 'guide')),
    expires_ms    INTEGER,
    turn_outcome  TEXT,
    turn_cost     REAL,
    started_ms    INTEGER NOT NULL,
    finished_ms   INTEGER,
    delivered_ms  INTEGER,
    bytes         INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(fire_id AS BLOB)) + length(CAST(request_hash AS BLOB))
        + coalesce(length(CAST(error AS BLOB)), 0) + coalesce(length(CAST(target AS BLOB)), 0)
        + coalesce(length(CAST(turn_outcome AS BLOB)), 0)
        + length(CAST(request AS BLOB)) + coalesce(length(CAST(result AS BLOB)), 0)
    ) STORED,
    request       TEXT NOT NULL CHECK(json_valid(request)),
    result        TEXT CHECK(result IS NULL OR json_valid(result)),
    PRIMARY KEY(fire_id, seq)
) STRICT;

CREATE INDEX automation_actions_queued ON automation_actions(fire_id, seq) WHERE status = 'queued';
"#
        )
    };
}

pub(crate) use actions_table;

macro_rules! rebuild_actions {
    ($kinds:ident, $previous:literal) => {
        concat!(
            "DROP INDEX automation_actions_queued;\nALTER TABLE automation_actions RENAME TO ",
            $previous,
            ";\n",
            $crate::automation::actions_table!($kinds),
            r#"
INSERT INTO automation_actions (
    fire_id, seq, kind, source_line, source_column, request_hash, request_cut, status, result_cut,
    error, target, delivery, expires_ms, turn_outcome, turn_cost, started_ms, finished_ms,
    delivered_ms, request, result
)
SELECT fire_id, seq, kind, source_line, source_column, request_hash, request_cut, status, result_cut,
    error, target, delivery, expires_ms, turn_outcome, turn_cost, started_ms, finished_ms,
    delivered_ms, request, result
FROM "#,
            $previous,
            ";\nDROP TABLE ",
            $previous,
            ";\n"
        )
    };
}
#[cfg(test)]
pub(crate) use rebuild_actions;

/// The column schema 22 added to `automation_firings`, which a rebuild adds the same way so the
/// table reads as a fresh database's.
macro_rules! firing_delivery_column {
    () => {
        "ALTER TABLE automation_firings ADD COLUMN delivery TEXT CHECK(delivery IS NULL OR json_valid(delivery));\n"
    };
}
pub(crate) use firing_delivery_column;

/// Moves every firing into a fresh `automation_firings` whose CHECK allows `$triggers`, and its
/// actions into a fresh `automation_actions` whose CHECK allows `$kinds`, since renaming the parent
/// repoints the actions' foreign key at the old table.
macro_rules! rebuild_firings {
    ($triggers:ident, $kinds:ident, $firings:literal, $actions:literal) => {
        concat!(
            "DROP INDEX automation_actions_queued;\nALTER TABLE automation_actions RENAME TO ",
            $actions,
            ";\nDROP INDEX automation_firings_by_automation;\nDROP INDEX automation_firings_pending;\n",
            "ALTER TABLE automation_firings RENAME TO ",
            $firings,
            ";\n",
            $crate::automation::firings_table!($triggers),
            $crate::automation::firing_delivery_column!(),
            r#"
INSERT INTO automation_firings (
    fire_id, session_id, automation, digest, trigger_kind, trigger_index, event_key, consumed,
    status, reason, error_kind, error_message, error_line, error_column, repeats, attempts,
    operations, state_outcome, event_cut, patch_cut, queued_ms, deferred_until_ms, started_ms,
    finished_ms, event, state_patch, delivery
)
SELECT fire_id, session_id, automation, digest, trigger_kind, trigger_index, event_key, consumed,
    status, reason, error_kind, error_message, error_line, error_column, repeats, attempts,
    operations, state_outcome, event_cut, patch_cut, queued_ms, deferred_until_ms, started_ms,
    finished_ms, event, state_patch, delivery
FROM "#,
            $firings,
            ";\n",
            $crate::automation::actions_table!($kinds),
            r#"
INSERT INTO automation_actions (
    fire_id, seq, kind, source_line, source_column, request_hash, request_cut, status, result_cut,
    error, target, delivery, expires_ms, turn_outcome, turn_cost, started_ms, finished_ms,
    delivered_ms, request, result
)
SELECT fire_id, seq, kind, source_line, source_column, request_hash, request_cut, status, result_cut,
    error, target, delivery, expires_ms, turn_outcome, turn_cost, started_ms, finished_ms,
    delivered_ms, request, result
FROM "#,
            $actions,
            ";\nDROP TABLE ",
            $actions,
            ";\nDROP TABLE ",
            $firings,
            ";\n"
        )
    };
}
pub(crate) use rebuild_firings;

/// The bindings of every automation a session armed, the script versions its
/// firings ran, the firings, and the actions each took. Small columns come
/// before the bodies so reading a row's status or `bytes` never walks its
/// overflow pages. Byte bounds live in this module rather than in CHECKs, so
/// raising one needs no table rebuild.
pub(crate) const TABLES: &str = tables!(current, current, current);
/// The original CHECKs, widened by the schema 37, 45 and 58 rebuilds and
/// narrowed by the schema 60 one.
pub(crate) const TABLES_V21: &str = tables!(v36, v57, v44);
/// Schema 58: firings take the `commission_finished` trigger.
pub(crate) const COMMISSION_TRIGGER_MIGRATION: &str =
    rebuild_firings!(v59, v59, "automation_firings_v57", "automation_actions_v57");
pub(crate) const BUNDLED_SCOPE_MIGRATION: &str = rebuild_bindings!(v44, "automation_bindings_v36");
pub(crate) const SESSION_SCOPE_MIGRATION: &str = concat!(
    rebuild_bindings!(current, "automation_bindings_v44"),
    rebuild_actions!(v59, "automation_actions_v44")
);
/// Schema 50: automations run as TypeScript, so every Rhai-era row goes: the
/// bindings that armed Rhai scripts with their Rhai-encoded state, the stored
/// sources, and the firings with their actions and queued deliveries.
pub(crate) const DROP_RHAI_AUTOMATIONS: &str = "
DELETE FROM automation_actions;
DELETE FROM automation_firings;
DELETE FROM automation_sources;
DELETE FROM automation_bindings;
";

#[cfg(test)]
pub(crate) fn session_dir(state_dir: &StateDir, session_id: SessionId) -> PathBuf {
    state_dir
        .path()
        .join(SESSIONS_DIR)
        .join(session_id.to_string())
        .join(SESSION_AUTOMATIONS_DIR)
}
