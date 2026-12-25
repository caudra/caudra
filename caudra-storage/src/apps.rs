//! Installed apps: each one's namespace, its key-value state and the ledger
//! of its tool calls. A run is recorded as started before the call does
//! anything, and its state writes commit in the same transaction that
//! finishes it, so no state changes without a ledger row that says why. A run
//! still started is one whose outcome is unknown; nothing retries it. App
//! source lives outside the database.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::str::FromStr;

use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Params, Row, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::now_millis;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::{AppId, AppRunId, SpaceId};
use crate::sessions::{SessionDatabase, SessionError, from_i64, id_from_row, to_i64};
use crate::spaces::{self, ItemKind, SpaceError};

const CLOCK_FIELD: &str = "app clock";
const STATE_VERSION_FIELD: &str = "app_installations.state_version";
const INSTALLED_AT_FIELD: &str = "app_installations.created_at";
const INSTALLATION_UPDATED_AT_FIELD: &str = "app_installations.updated_at";
const STATE_CLOCK_FIELD: &str = "app_installations.state_clock";
const ACTIVITY_CLOCK_FIELD: &str = "app_installations.activity_clock";
const PAUSED_AT_FIELD: &str = "app_trigger_pauses.paused_at";
const OCCURRENCE_STARTED_AT_FIELD: &str = "app_occurrences.started_at";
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
const SCHEDULED_FOR_FIELD: &str = "app_occurrences.scheduled_for";
const OCCURRENCE_STATUS_FIELD: &str = "app_occurrences.status";
const OCCURRENCE_CURSOR_FIELD: &str = "app occurrence cursor";
const OCCURRENCE_KIND_FIELD: &str = "app_occurrences.kind";
const USED_AT_FIELD: &str = "app_session_uses.used_at";
const USE_KIND_FIELD: &str = "app session use";
/// How many sessions each app remembers as the last to check it out or publish it.
const MAX_SESSION_USES: i64 = 20;
/// Why an occurrence whose leases kept expiring before its run started failed.
pub const LEASES_EXHAUSTED: &str =
    "the scheduler leased it its maximum number of times without starting its run";
const CONFLICT_ERROR: &str = "state_conflict";
const LIMIT_ERROR: &str = "state_limit";
const STATE_VERSION_ERROR: &str = "state_version";
const SPACE_ACTOR: &str = "apps";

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
CREATE TABLE app_occurrences (
    id            INTEGER PRIMARY KEY,
    installation  BLOB NOT NULL REFERENCES app_installations(id) ON DELETE CASCADE,
    trigger_name  TEXT NOT NULL,
    kind          TEXT NOT NULL CHECK(kind IN ('schedule', 'webhook', 'commission')),
    definition    TEXT NOT NULL,
    occurrence    TEXT NOT NULL,
    scheduled_for INTEGER NOT NULL,
    status        TEXT NOT NULL CHECK(status IN ('pending', 'leased', 'started', 'completed', 'failed', 'refused', 'skipped', 'limited')),
    lease_holder  TEXT,
    lease_expires INTEGER,
    attempts      INTEGER NOT NULL DEFAULT 0,
    run           BLOB REFERENCES app_runs(id) ON DELETE SET NULL,
    event         TEXT CHECK(json_valid(event)),
    detail        TEXT,
    started_at    INTEGER,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    UNIQUE (installation, trigger_name, occurrence)
) STRICT;
CREATE INDEX app_occurrences_status ON app_occurrences(status, scheduled_for, id);
CREATE INDEX app_occurrences_trigger ON app_occurrences(installation, trigger_name, scheduled_for);
CREATE INDEX app_occurrences_started ON app_occurrences(installation, trigger_name, started_at)
    WHERE started_at IS NOT NULL;
CREATE INDEX app_occurrences_run ON app_occurrences(run);
CREATE TABLE app_commissions (
    session      TEXT PRIMARY KEY NOT NULL,
    installation BLOB NOT NULL REFERENCES app_installations(id) ON DELETE CASCADE,
    trigger_name TEXT NOT NULL,
    created_at   INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX app_commissions_installation ON app_commissions(installation);
"#;

/// What the apps page reads: an activity counter each run, occurrence, binding and pause change
/// bumps, the paused triggers, and indexes over the runs still open and the runs by when they
/// finished.
pub(crate) const ACTIVITY_SCHEMA: &str = r#"
ALTER TABLE app_installations ADD COLUMN activity_clock INTEGER NOT NULL DEFAULT 0;
CREATE INDEX app_runs_open ON app_runs(installation, started_at, id) WHERE status = 'started';
CREATE INDEX app_runs_finished ON app_runs(installation, finished_at, id) WHERE status != 'started';
CREATE TABLE app_trigger_pauses (
    installation BLOB NOT NULL REFERENCES app_installations(id) ON DELETE CASCADE,
    trigger_name TEXT NOT NULL,
    paused_at    INTEGER NOT NULL,
    PRIMARY KEY (installation, trigger_name)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER app_runs_begun AFTER INSERT ON app_runs BEGIN
    UPDATE app_installations SET activity_clock = activity_clock + 1 WHERE id = NEW.installation;
END;
CREATE TRIGGER app_runs_ended AFTER UPDATE OF status ON app_runs BEGIN
    UPDATE app_installations SET activity_clock = activity_clock + 1 WHERE id = NEW.installation;
END;
CREATE TRIGGER app_occurrences_recorded AFTER INSERT ON app_occurrences BEGIN
    UPDATE app_installations SET activity_clock = activity_clock + 1 WHERE id = NEW.installation;
END;
CREATE TRIGGER app_occurrences_moved AFTER UPDATE OF status ON app_occurrences
    WHEN NEW.status != OLD.status BEGIN
    UPDATE app_installations SET activity_clock = activity_clock + 1 WHERE id = NEW.installation;
END;
CREATE TRIGGER app_bindings_granted AFTER INSERT ON app_bindings BEGIN
    UPDATE app_installations SET activity_clock = activity_clock + 1 WHERE id = NEW.installation;
END;
CREATE TRIGGER app_bindings_regranted AFTER UPDATE ON app_bindings BEGIN
    UPDATE app_installations SET activity_clock = activity_clock + 1 WHERE id = NEW.installation;
END;
CREATE TRIGGER app_trigger_paused AFTER INSERT ON app_trigger_pauses BEGIN
    UPDATE app_installations SET activity_clock = activity_clock + 1 WHERE id = NEW.installation;
END;
CREATE TRIGGER app_trigger_resumed AFTER DELETE ON app_trigger_pauses BEGIN
    UPDATE app_installations SET activity_clock = activity_clock + 1 WHERE id = OLD.installation;
END;
"#;

/// Schema 74: the sessions that last checked out or published each app, and an index over the
/// runs sessions called, so the apps page can name the sessions that used an app.
pub(crate) const SESSION_USES_SCHEMA: &str = r#"
CREATE TABLE app_session_uses (
    installation BLOB NOT NULL REFERENCES app_installations(id) ON DELETE CASCADE,
    session      TEXT NOT NULL,
    kind         TEXT NOT NULL CHECK(kind IN ('checkout', 'publish')),
    used_at      INTEGER NOT NULL,
    PRIMARY KEY (installation, session)
) STRICT, WITHOUT ROWID;
CREATE INDEX app_session_uses_recent ON app_session_uses(installation, used_at);
CREATE INDEX app_runs_sessions ON app_runs(installation, principal_id, started_at)
    WHERE principal = 'session' AND principal_id IS NOT NULL;
"#;

const INSTALL: &str = "INSERT INTO app_installations (id, name, created_at, updated_at) \
     VALUES (?1, ?2, ?3, ?3) ON CONFLICT (name) DO NOTHING";
macro_rules! installation_columns {
    () => {
        "SELECT id, name, state_version, created_at, updated_at, state_clock, activity_clock \
         FROM app_installations"
    };
}
const SELECT_INSTALLATION: &str = concat!(installation_columns!(), " WHERE name = ?1");
const SELECT_INSTALLATIONS: &str = concat!(installation_columns!(), " ORDER BY name");
const UNINSTALL: &str = "DELETE FROM app_installations WHERE id = ?1 RETURNING name";
const UNINSTALL_NAMED: &str = "DELETE FROM app_installations WHERE name = ?1";
const INSTALL_NEW: &str = "INSERT INTO app_installations (id, name, created_at, updated_at) \
     VALUES (?1, ?2, ?3, ?3)";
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
macro_rules! run_columns {
    () => {
        "SELECT r.id, r.installation, r.revision, r.tool, r.principal, r.principal_id, r.status, \
         r.input_digest, r.effects, r.outcome, r.started_at, r.finished_at, o.occurrence"
    };
}
macro_rules! newest_finished {
    ($column:literal) => {
        concat!(
            "(SELECT ",
            $column,
            " FROM app_runs WHERE installation = i.id AND status != 'started' \
             ORDER BY finished_at DESC, id DESC LIMIT 1)"
        )
    };
}
macro_rules! latest_run {
    ($($run:tt)+) => {
        concat!(
            run_columns!(),
            " FROM app_installations i JOIN app_runs r ON r.id = ",
            $($run)+,
            " LEFT JOIN app_occurrences o ON o.run = r.id WHERE ?1 IS NULL OR i.id = ?1"
        )
    };
}
const SELECT_RUNS: &str = concat!(
    run_columns!(),
    " FROM app_runs r LEFT JOIN app_occurrences o ON o.run = r.id \
     WHERE r.installation = ?1 AND (?2 IS NULL \
     OR (r.started_at, r.id) < (SELECT started_at, id FROM app_runs WHERE id = ?2)) \
     ORDER BY r.started_at DESC, r.id DESC LIMIT ?3"
);
const SELECT_RUN: &str = concat!(
    run_columns!(),
    " FROM app_runs r LEFT JOIN app_occurrences o ON o.run = r.id \
     WHERE r.installation = ?1 AND r.id = ?2"
);
/// The run that finished last, and the newest run still started no earlier than that one
/// started: a run a later finished run overtook was left started by a server that stopped.
const LATEST_RUNS: &str = concat!(
    latest_run!(newest_finished!("id")),
    " UNION ALL ",
    latest_run!(concat!(
        "(SELECT id FROM app_runs WHERE installation = i.id AND status = 'started' \
         AND started_at >= coalesce(",
        newest_finished!("started_at"),
        ", 0) ORDER BY started_at DESC, id DESC LIMIT 1)"
    ))
);
const RECEIPT: &str = "UPDATE app_occurrences SET status = ?2, event = NULL, lease_holder = NULL, \
     lease_expires = NULL, updated_at = ?3 WHERE run = ?1";

const RECORD_OCCURRENCE: &str = "INSERT INTO app_occurrences (installation, trigger_name, kind, \
     definition, occurrence, scheduled_for, status, event, detail, created_at, updated_at) \
     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10 \
     WHERE EXISTS (SELECT 1 FROM app_installations WHERE id = ?1) \
     ON CONFLICT (installation, trigger_name, occurrence) DO NOTHING";
const OCCURRENCE_EXISTS: &str = "SELECT EXISTS (SELECT 1 FROM app_occurrences \
     WHERE installation = ?1 AND trigger_name = ?2 AND occurrence = ?3)";
const OCCURRENCE_CURSOR: &str = "SELECT max(scheduled_for) FROM app_occurrences \
     WHERE installation = ?1 AND trigger_name = ?2 AND kind = 'schedule'";
macro_rules! claimable {
    () => {
        "(o.status = 'pending' OR (o.status = 'leased' AND o.lease_expires <= ?1))"
    };
}
const ANY_CLAIMABLE: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM app_occurrences o WHERE ",
    claimable!(),
    ")"
);
const CLAIMABLE: &str = concat!(
    "SELECT o.id, o.installation, i.name, o.trigger_name, o.kind, o.definition, o.occurrence, \
     o.scheduled_for, o.event, o.attempts FROM app_occurrences o \
     JOIN app_installations i ON i.id = o.installation WHERE ",
    claimable!(),
    " ORDER BY o.scheduled_for, o.id LIMIT ?2"
);
const LEASE: &str = "UPDATE app_occurrences SET status = 'leased', lease_holder = ?2, \
     lease_expires = ?3, attempts = attempts + 1, detail = NULL, updated_at = ?4 WHERE id = ?1";
const HOLD_BACK: &str = "UPDATE app_occurrences SET attempts = max(attempts - 1, 0), detail = ?3, \
     updated_at = ?4 WHERE id = ?1 AND status = 'leased' AND lease_holder = ?2";
const RELEASE_HELD_BACK: &str = "UPDATE app_occurrences SET lease_expires = ?2, updated_at = ?2 \
     WHERE status = 'leased' AND lease_holder = ?1 AND run IS NULL AND detail IS NOT NULL";
const SETTLE_EXHAUSTED: &str = "UPDATE app_occurrences SET status = ?2, detail = ?3, \
     event = NULL, lease_holder = NULL, lease_expires = NULL, updated_at = ?4 \
     WHERE id = ?1 AND status IN ('pending', 'leased')";
const SETTLE_LEASED: &str = "UPDATE app_occurrences SET status = ?3, detail = ?4, \
     event = NULL, lease_holder = NULL, lease_expires = NULL, updated_at = ?5 \
     WHERE id = ?1 AND status = 'leased' AND lease_holder = ?2";
const HELD_LEASE: &str =
    "SELECT status, lease_holder, trigger_name FROM app_occurrences WHERE id = ?1";
const START_OCCURRENCE: &str = "UPDATE app_occurrences SET status = 'started', run = ?2, \
     started_at = ?3, updated_at = ?4 WHERE id = ?1";
const COUNT_STARTED: &str = "SELECT count(*) FROM app_occurrences WHERE installation = ?1 \
     AND trigger_name = ?2 AND started_at > ?3 AND started_at <= ?4";
const COUNT_WAITING: &str = "SELECT count(*) FROM app_occurrences WHERE installation = ?1 \
     AND trigger_name = ?2 AND status IN ('pending', 'leased')";
const COUNT_SKIPPED: &str = "SELECT count(*) FROM app_occurrences WHERE installation = ?1 \
     AND trigger_name = ?2 AND status = 'skipped' AND scheduled_for > ?3 AND scheduled_for <= ?4";
const SETTLE_WAITING: &str = "UPDATE app_occurrences SET status = 'skipped', detail = ?3, \
     event = NULL, lease_holder = NULL, lease_expires = NULL, updated_at = ?4 \
     WHERE installation = ?1 AND trigger_name = ?2 AND status IN ('pending', 'leased')";
const DISMISS_RUN: &str = "UPDATE app_runs SET status = 'failed', outcome = ?3, finished_at = ?4 \
     WHERE id = ?1 AND installation = ?2 AND status = 'started'";
const DISMISS_OCCURRENCE: &str = "UPDATE app_occurrences SET status = 'failed', detail = ?2, \
     event = NULL, lease_holder = NULL, lease_expires = NULL, updated_at = ?3 WHERE run = ?1";
const PRUNE_SETTLED: &str = "DELETE FROM app_occurrences WHERE kind IN ('schedule', 'commission') \
     AND status IN ('completed', 'failed', 'refused', 'skipped', 'limited') \
     AND scheduled_for < ?1 AND (started_at IS NULL OR started_at < ?1) \
     AND (kind = 'commission' OR scheduled_for < (SELECT max(c.scheduled_for) \
     FROM app_occurrences c WHERE c.installation = app_occurrences.installation \
     AND c.trigger_name = app_occurrences.trigger_name AND c.kind = 'schedule'))";
macro_rules! occurrence_columns {
    () => {
        "SELECT id, trigger_name, kind, occurrence, scheduled_for, status, detail, run, \
         started_at, created_at, updated_at, installation"
    };
}
const SELECT_OCCURRENCES: &str = concat!(
    occurrence_columns!(),
    " FROM app_occurrences WHERE installation = ?1 AND (?2 IS NULL OR trigger_name = ?2) \
     AND (?3 IS NULL OR (scheduled_for, id) < (?3, ?4)) \
     ORDER BY scheduled_for DESC, id DESC LIMIT ?5"
);
/// SQLite takes the bare columns of a group from the row that holds its `max`.
const LATEST_OCCURRENCES: &str = concat!(
    occurrence_columns!(),
    ", max(scheduled_for) FROM app_occurrences \
     WHERE status NOT IN ('pending', 'leased') AND (?1 IS NULL OR installation = ?1) \
     GROUP BY installation, trigger_name"
);
const LATEST_LIMITED: &str = "SELECT installation, trigger_name, max(updated_at) \
     FROM app_occurrences WHERE status = 'limited' AND updated_at >= ?2 \
     AND (?1 IS NULL OR installation = ?1) GROUP BY installation, trigger_name";

const PAUSE: &str = "INSERT INTO app_trigger_pauses (installation, trigger_name, paused_at) \
     SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM app_installations WHERE id = ?1) \
     ON CONFLICT (installation, trigger_name) DO NOTHING";
const RESUME: &str = "DELETE FROM app_trigger_pauses WHERE installation = ?1 AND trigger_name = ?2";
const RETAIN_PAUSES: &str = "DELETE FROM app_trigger_pauses WHERE installation = ?1 \
     AND trigger_name NOT IN (SELECT value FROM json_each(?2))";
const IS_PAUSED: &str = "SELECT EXISTS (SELECT 1 FROM app_trigger_pauses \
     WHERE installation = ?1 AND trigger_name = ?2)";
const SELECT_PAUSES: &str = "SELECT installation, trigger_name, paused_at FROM app_trigger_pauses \
     WHERE ?1 IS NULL OR installation = ?1";

const RECORD_COMMISSION: &str = "INSERT INTO app_commissions (session, installation, \
     trigger_name, created_at) SELECT ?1, ?2, ?3, ?4 \
     WHERE EXISTS (SELECT 1 FROM app_installations WHERE id = ?2) \
     ON CONFLICT (session) DO NOTHING";
const TAKE_COMMISSION: &str =
    "DELETE FROM app_commissions WHERE session = ?1 RETURNING installation, trigger_name";
const OPEN_COMMISSIONS: &str = "SELECT session FROM app_commissions ORDER BY created_at, session";

const RECORD_SESSION_USE: &str = "INSERT INTO app_session_uses (installation, session, kind, \
     used_at) SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM app_installations WHERE id = ?1) \
     ON CONFLICT (installation, session) DO UPDATE SET kind = excluded.kind, \
     used_at = excluded.used_at";
const TRIM_SESSION_USES: &str = "DELETE FROM app_session_uses WHERE installation = ?1 \
     AND session NOT IN (SELECT session FROM app_session_uses WHERE installation = ?1 \
     ORDER BY used_at DESC, session DESC LIMIT ?2)";
/// Each session's newest use, a publish before a checkout before a run at the same time.
const SESSION_USERS: &str = "SELECT session, kind, used_at FROM ( \
     SELECT session, kind, used_at, row_number() OVER (PARTITION BY session ORDER BY used_at DESC, \
     CASE kind WHEN 'publish' THEN 0 WHEN 'checkout' THEN 1 ELSE 2 END) AS newest FROM ( \
     SELECT principal_id AS session, 'run' AS kind, max(started_at) AS used_at FROM app_runs \
     WHERE installation = ?1 AND principal = 'session' AND principal_id IS NOT NULL \
     GROUP BY principal_id \
     UNION ALL SELECT session, kind, used_at FROM app_session_uses WHERE installation = ?1)) \
     WHERE newest = 1 ORDER BY used_at DESC, session LIMIT ?2";

const UNBIND_ALL: &str = "DELETE FROM app_bindings WHERE installation = ?1";
const BIND: &str = "INSERT INTO app_bindings (installation, role, service, connection, label, \
     identity, granted_methods, revision, granted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
     ON CONFLICT (installation, role) DO UPDATE SET service = excluded.service, \
     connection = excluded.connection, label = excluded.label, identity = excluded.identity, \
     granted_methods = excluded.granted_methods, revision = excluded.revision, \
     granted_at = excluded.granted_at";
const SELECT_BINDINGS: &str = "SELECT role, service, connection, label, identity, \
     granted_methods, revision, granted_at FROM app_bindings WHERE installation = ?1 ORDER BY role";
const SELECT_ALL_BINDINGS: &str = "SELECT role, service, connection, label, identity, \
     granted_methods, revision, granted_at, installation FROM app_bindings \
     WHERE ?1 IS NULL OR installation = ?1 ORDER BY installation, role";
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

text_enum!(OccurrenceStatus as "app occurrence status" {
    Pending = "pending",
    Leased = "leased",
    Started = "started",
    Completed = "completed",
    Failed = "failed",
    Refused = "refused",
    Skipped = "skipped",
    Limited = "limited",
});

text_enum!(OccurrenceKind as "app occurrence kind" {
    Schedule = "schedule",
    Webhook = "webhook",
    Commission = "commission",
});

text_enum!(SessionUse as "app session use" {
    Run = "run",
    Checkout = "checkout",
    Publish = "publish",
});

text_enum!(SourceUse as "app source use" {
    Checkout = "checkout",
    Publish = "publish",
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
    /// Moves as a run starts or ends, an occurrence is recorded or changes status, a role is
    /// bound, or a trigger is paused or resumed.
    pub activity_clock: u64,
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
    /// The key of the trigger occurrence the run is for.
    pub occurrence: Option<String>,
}

/// A session that used an app, by what it did last and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionUser {
    pub session: String,
    pub used_at: u64,
    pub via: SessionUse,
}

/// A trigger occurrence to record: one scheduled instant or one webhook delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOccurrence<'a> {
    pub installation: AppId,
    pub trigger: &'a str,
    pub kind: OccurrenceKind,
    /// The fingerprint of the trigger definition that admitted it; a run starts only while
    /// that definition is still active.
    pub definition: &'a str,
    /// Unique per installation and trigger, so an occurrence is recorded once.
    pub key: &'a str,
    /// Unix milliseconds.
    pub scheduled_for: u64,
    /// `Pending` to run it, `Skipped` to note it without running it.
    pub status: OccurrenceStatus,
    /// JSON text the handler receives, kept until the run starts.
    pub event: Option<&'a str>,
    pub detail: Option<&'a str>,
}

/// An occurrence this holder leased to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedOccurrence {
    pub id: i64,
    pub installation: AppId,
    pub app: String,
    pub trigger: String,
    pub kind: OccurrenceKind,
    pub definition: String,
    pub key: String,
    /// Unix milliseconds.
    pub scheduled_for: u64,
    /// JSON text.
    pub event: Option<String>,
}

/// What one claim leased.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Claim {
    pub occurrences: Vec<ClaimedOccurrence>,
    /// The claim read as many rows as it was allowed, failed ones included, so more may wait.
    pub full: bool,
}

/// How many runs of one trigger may start in a rolling window that ends at `now`: the
/// half-open interval `(now - window_ms, now]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    /// Unix milliseconds.
    pub now: u64,
    pub window_ms: u64,
    pub runs: u32,
}

/// What became of a webhook delivery offered to the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Accepted,
    /// An occurrence of the trigger has the key already.
    Duplicate,
    /// The runs started in the window and the occurrences waiting to run fill the budget.
    Limited,
    /// The trigger is paused: the delivery was recorded as skipped, saying so.
    Paused,
}

/// A leased occurrence about to start its run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerStart<'a> {
    pub occurrence: i64,
    pub holder: &'a str,
    pub budget: Budget,
    /// Why the occurrence settles as limited when the budget is spent.
    pub limited: &'a str,
    /// Why the occurrence settles as skipped while its trigger is paused.
    pub paused: &'a str,
    /// A dependency of the app does not hold, which keeps the run from starting once neither
    /// the pause nor the budget settled the occurrence.
    pub held_back: Option<HeldBack<'a>>,
}

/// Why an occurrence's run does not start, and whether it waits for the dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBack<'a> {
    pub detail: &'a str,
    /// It stays leased until its lease runs out, the lease not counted against its attempts;
    /// else it settles as refused.
    pub wait: bool,
}

/// What starting a leased occurrence came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    Run(AppRunId),
    /// The trigger started its budget of runs in the window; the occurrence settled as limited.
    Limited,
    /// The trigger is paused; the occurrence settled as skipped.
    Paused,
    /// A dependency does not hold; the occurrence settled as refused.
    Refused,
    /// A dependency does not hold; the occurrence waits for it, leased.
    Waiting,
}

/// An occurrence as the ledger lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccurrenceRecord {
    /// What pages of occurrences continue before.
    pub id: i64,
    pub trigger: String,
    pub kind: OccurrenceKind,
    pub key: String,
    /// Unix milliseconds.
    pub scheduled_for: u64,
    pub status: OccurrenceStatus,
    pub detail: Option<String>,
    pub run: Option<AppRunId>,
    /// Unix milliseconds, once its run started.
    pub started_at: Option<u64>,
    /// Unix milliseconds.
    pub created_at: u64,
    pub updated_at: u64,
}

/// A place in a trigger's occurrences, newest first: the occurrence's `scheduled_for` and `id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OccurrenceCursor {
    pub scheduled_for: u64,
    pub id: i64,
}

impl From<&OccurrenceRecord> for OccurrenceCursor {
    fn from(record: &OccurrenceRecord) -> Self {
        Self {
            scheduled_for: record.scheduled_for,
            id: record.id,
        }
    }
}

impl fmt::Display for OccurrenceCursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}", self.scheduled_for, self.id)
    }
}

impl FromStr for OccurrenceCursor {
    type Err = UnknownVariant;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.split_once('.')
            .and_then(|(scheduled_for, id)| {
                Some(Self {
                    scheduled_for: scheduled_for.parse().ok()?,
                    id: id.parse().ok()?,
                })
            })
            .ok_or_else(|| UnknownVariant {
                kind: OCCURRENCE_CURSOR_FIELD,
                value: text.to_owned(),
            })
    }
}

/// What the ledger holds of one app at a glance: what its health and summary read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppActivity {
    /// The newest run that finished.
    pub finished: Option<RunRecord>,
    /// The newest run still started.
    pub open: Option<RunRecord>,
    /// Each trigger's newest occurrence that left the queue, by trigger name.
    pub latest: BTreeMap<String, OccurrenceRecord>,
    /// When each trigger last settled an occurrence as limited since the instant asked, unix
    /// milliseconds, by trigger name.
    pub limited: BTreeMap<String, u64>,
    /// When each paused trigger was paused, unix milliseconds, by trigger name.
    pub paused: BTreeMap<String, u64>,
    /// By role.
    pub bindings: Vec<AppBinding>,
}

/// A trigger to resume, and the schedule occurrence that stands for those it missed while
/// paused, recorded as skipped so its schedule catches up on none of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume<'a> {
    pub trigger: &'a str,
    pub missed: Option<NewOccurrence<'a>>,
}

/// How long a lease holds and how often an occurrence may be leased before it fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseTerms<'a> {
    pub holder: &'a str,
    /// Unix milliseconds.
    pub now: u64,
    pub lease_ms: u64,
    pub max_attempts: u32,
}

/// The occurrence that reports how a commissioned session's first turn ended, keyed by the
/// session, under the name of the trigger that commissioned it, so its run counts against that
/// trigger's budget, with `definition`, recorded for `at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommissionEnd<'a> {
    pub session: &'a str,
    pub definition: &'a str,
    pub at: u64,
    /// Why the occurrence is recorded as skipped, `None` to run it.
    pub detail: Option<&'a str>,
    /// Why it is recorded as skipped while that trigger is paused.
    pub paused: &'a str,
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
    #[error(transparent)]
    Space(#[from] SpaceError),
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
    #[error("trigger occurrence {0} is no longer leased to this scheduler")]
    LeaseLost(i64),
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

    /// Installs the app `name` afresh in `space`, in one transaction with removing any
    /// installation of the name left behind, with its state, runs, bindings, occurrences,
    /// pauses and shares. A name an app of another space has is taken.
    pub fn reinstall_app(&self, name: &str, space: SpaceId) -> Result<AppId, AppError> {
        let id = AppId::generate();
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let removed = transaction
            .prepare_cached(UNINSTALL_NAMED)?
            .execute([name])?;
        if removed > 0 && spaces::home(&transaction, ItemKind::App, name)? != space {
            return Err(AppError::NameTaken(name.to_owned()));
        }
        transaction.prepare_cached(INSTALL_NEW)?.execute(params![
            id.as_bytes().as_slice(),
            name,
            now
        ])?;
        spaces::forget(&transaction, ItemKind::App, name, SPACE_ACTOR)?;
        spaces::place(&transaction, ItemKind::App, name, space, SPACE_ACTOR)?;
        transaction.commit()?;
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

    /// Removes the app with its state and its run ledger, and forgets which spaces had it.
    pub fn uninstall_app(&self, app: AppId) -> Result<(), AppError> {
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let name: String = transaction
            .prepare_cached(UNINSTALL)?
            .query_row([app.as_bytes().as_slice()], |row| row.get(0))
            .optional()?
            .ok_or(AppError::NotInstalled(app))?;
        spaces::forget(&transaction, ItemKind::App, &name, SPACE_ACTOR)?;
        transaction.commit()?;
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
        begin_run(self.connection(), &start, now()?)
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
        transaction.prepare_cached(RECEIPT)?.execute(params![
            run.as_bytes().as_slice(),
            status.as_str(),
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
            bindings.push(binding_from_row(row)?);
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

    /// Records an occurrence unless one of its trigger has the same key. Whether it was new.
    pub fn record_app_occurrence(&self, occurrence: NewOccurrence<'_>) -> Result<bool, AppError> {
        record_occurrence(self.connection(), &occurrence, now()?)
    }

    /// Records the occurrences of the app's `trigger` a pass of its schedule found due, each
    /// unless one has the same key, in one transaction, unless the trigger is paused. Whether
    /// it was not.
    pub fn record_app_schedule(
        &self,
        app: AppId,
        trigger: &str,
        occurrences: &[NewOccurrence<'_>],
    ) -> Result<bool, AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        if paused(&transaction, app, trigger)? {
            return Ok(false);
        }
        for occurrence in occurrences {
            record_occurrence(&transaction, occurrence, now)?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Records a webhook delivery to run unless its trigger has an occurrence with the same key,
    /// which makes it a duplicate whatever the budget, it is paused, which records it as skipped
    /// while the occurrences skipped in the budget's window leave room, or the trigger's runs
    /// started in the budget's window and its occurrences still waiting fill the budget. It is
    /// paused for the `detail` it comes with, or for `paused_detail` while its trigger is. One
    /// transaction.
    pub fn admit_app_delivery(
        &self,
        occurrence: NewOccurrence<'_>,
        budget: &Budget,
        paused_detail: &str,
    ) -> Result<Admission, AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let app = occurrence.installation.as_bytes();
        let exists: bool = transaction.prepare_cached(OCCURRENCE_EXISTS)?.query_row(
            params![app.as_slice(), occurrence.trigger, occurrence.key],
            |row| row.get(0),
        )?;
        if exists {
            return Ok(Admission::Duplicate);
        }
        let trigger_paused = paused(&transaction, occurrence.installation, occurrence.trigger)?;
        if let Some(reason) = (occurrence.detail).or(trigger_paused.then_some(paused_detail)) {
            let skipped = in_window(
                &transaction,
                COUNT_SKIPPED,
                occurrence.installation,
                occurrence.trigger,
                budget,
            )?;
            if skipped >= u64::from(budget.runs) {
                return Ok(Admission::Limited);
            }
            let skipped = NewOccurrence {
                status: OccurrenceStatus::Skipped,
                event: None,
                detail: Some(reason),
                ..occurrence
            };
            record_occurrence(&transaction, &skipped, now)?;
            transaction.commit()?;
            return Ok(Admission::Paused);
        }
        let waiting = count(
            &transaction,
            COUNT_WAITING,
            params![app.as_slice(), occurrence.trigger],
        )?;
        let spent = started_in(
            &transaction,
            occurrence.installation,
            occurrence.trigger,
            budget,
        )?;
        if spent.saturating_add(waiting) >= u64::from(budget.runs) {
            return Ok(Admission::Limited);
        }
        let admitted = match record_occurrence(&transaction, &occurrence, now)? {
            true => Admission::Accepted,
            false => Admission::Duplicate,
        };
        transaction.commit()?;
        Ok(admitted)
    }

    /// The latest instant a schedule occurrence of the trigger was recorded for, in unix
    /// milliseconds.
    pub fn app_occurrence_cursor(
        &self,
        app: AppId,
        trigger: &str,
    ) -> Result<Option<u64>, AppError> {
        let latest: Option<i64> = self
            .connection()
            .prepare_cached(OCCURRENCE_CURSOR)?
            .query_row(params![app.as_bytes().as_slice(), trigger], |row| {
                row.get(0)
            })?;
        Ok(latest
            .map(|latest| from_i64(latest, SCHEDULED_FOR_FIELD))
            .transpose()?)
    }

    /// Leases up to `limit` occurrences waiting to run, the earliest first, to `terms.holder`:
    /// pending ones and those whose lease expired before their run started. One leased
    /// `max_attempts` times already fails instead. A started run is never leased again. Only a
    /// read runs while nothing waits, so an idle claim never takes the write lock.
    pub fn claim_app_occurrences(
        &self,
        terms: &LeaseTerms<'_>,
        limit: usize,
    ) -> Result<Claim, AppError> {
        let now = to_i64(terms.now, CLOCK_FIELD)?;
        let waiting: bool = self
            .connection()
            .prepare_cached(ANY_CLAIMABLE)?
            .query_row([now], |row| row.get(0))?;
        if !waiting {
            return Ok(Claim::default());
        }
        let expires = to_i64(terms.now.saturating_add(terms.lease_ms), CLOCK_FIELD)?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let mut claimed = Vec::new();
        let mut exhausted = Vec::new();
        {
            let mut statement = transaction.prepare_cached(CLAIMABLE)?;
            let mut rows = statement.query(params![now, to_i64(limit, LIMIT_FIELD)?])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let attempts: i64 = row.get(9)?;
                if attempts >= i64::from(terms.max_attempts) {
                    exhausted.push(id);
                    continue;
                }
                claimed.push(ClaimedOccurrence {
                    id,
                    installation: id_from_row(row, 1)?,
                    app: row.get(2)?,
                    trigger: row.get(3)?,
                    kind: parse_column(row, 4, OCCURRENCE_KIND_FIELD)?,
                    definition: row.get(5)?,
                    key: row.get(6)?,
                    scheduled_for: from_i64(row.get(7)?, SCHEDULED_FOR_FIELD)?,
                    event: row.get(8)?,
                });
            }
        }
        let full = claimed.len() + exhausted.len() >= limit;
        for id in exhausted {
            transaction
                .prepare_cached(SETTLE_EXHAUSTED)?
                .execute(params![
                    id,
                    OccurrenceStatus::Failed.as_str(),
                    LEASES_EXHAUSTED,
                    now
                ])?;
        }
        for occurrence in &claimed {
            transaction.prepare_cached(LEASE)?.execute(params![
                occurrence.id,
                terms.holder,
                expires,
                now
            ])?;
        }
        transaction.commit()?;
        Ok(Claim {
            occurrences: claimed,
            full,
        })
    }

    /// Records a call of a trigger's handler as started, and its leased occurrence as started
    /// by it at `start.budget.now`, in one transaction: a crash after this leaves both started,
    /// and neither is ever run again. While the trigger is paused, the occurrence settles as
    /// skipped instead, and when it started its budget of runs in the window already, as
    /// limited; no run starts.
    pub fn begin_app_trigger_run(
        &self,
        run: RunStart<'_>,
        start: &TriggerStart<'_>,
    ) -> Result<Started, AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let held: Option<(String, Option<String>, String)> = transaction
            .prepare_cached(HELD_LEASE)?
            .query_row([start.occurrence], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?;
        let leased = OccurrenceStatus::Leased.as_str();
        let Some((_, _, trigger)) =
            held.filter(|(status, by, _)| status == leased && by.as_deref() == Some(start.holder))
        else {
            return Err(AppError::LeaseLost(start.occurrence));
        };
        if paused(&transaction, run.installation, &trigger)? {
            transaction.prepare_cached(SETTLE_LEASED)?.execute(params![
                start.occurrence,
                start.holder,
                OccurrenceStatus::Skipped.as_str(),
                start.paused,
                now
            ])?;
            transaction.commit()?;
            return Ok(Started::Paused);
        }
        let budget = &start.budget;
        if started_in(&transaction, run.installation, &trigger, budget)? >= u64::from(budget.runs) {
            transaction.prepare_cached(SETTLE_LEASED)?.execute(params![
                start.occurrence,
                start.holder,
                OccurrenceStatus::Limited.as_str(),
                start.limited,
                now
            ])?;
            transaction.commit()?;
            return Ok(Started::Limited);
        }
        if let Some(held_back) = &start.held_back {
            let held = match held_back.wait {
                true => {
                    transaction.prepare_cached(HOLD_BACK)?.execute(params![
                        start.occurrence,
                        start.holder,
                        held_back.detail,
                        now
                    ])?;
                    Started::Waiting
                }
                false => {
                    transaction.prepare_cached(SETTLE_LEASED)?.execute(params![
                        start.occurrence,
                        start.holder,
                        OccurrenceStatus::Refused.as_str(),
                        held_back.detail,
                        now
                    ])?;
                    Started::Refused
                }
            };
            transaction.commit()?;
            return Ok(held);
        }
        let id = begin_run(&transaction, &run, now)?;
        transaction
            .prepare_cached(START_OCCURRENCE)?
            .execute(params![
                start.occurrence,
                id.as_bytes().as_slice(),
                to_i64(budget.now, CLOCK_FIELD)?,
                now
            ])?;
        transaction.commit()?;
        Ok(Started::Run(id))
    }

    /// Makes every occurrence `holder` holds back for a dependency leasable again at `now`, as
    /// a change of what apps depend on may let it run. How many.
    pub fn release_held_back_app_occurrences(
        &self,
        holder: &str,
        now: u64,
    ) -> Result<usize, AppError> {
        Ok(self
            .connection()
            .prepare_cached(RELEASE_HELD_BACK)?
            .execute(params![holder, to_i64(now, CLOCK_FIELD)?])?)
    }

    /// Ends an occurrence `holder` leased and started no run for, as skipped or failed, saying
    /// why. Whether `holder` still held it.
    pub fn settle_app_occurrence(
        &self,
        occurrence: i64,
        holder: &str,
        status: OccurrenceStatus,
        detail: &str,
    ) -> Result<bool, AppError> {
        let settled = self
            .connection()
            .prepare_cached(SETTLE_LEASED)?
            .execute(params![occurrence, holder, status.as_str(), detail, now()?])?;
        Ok(settled == 1)
    }

    /// Deletes the settled occurrences of schedules and commissions recorded and started before
    /// `before`, in unix milliseconds, but the latest schedule occurrence of each trigger, which
    /// the catch-up reads.
    /// Webhook occurrences stay: their keys keep a replayed delivery from running again. How
    /// many went.
    pub fn prune_app_occurrences(&self, before: u64) -> Result<usize, AppError> {
        Ok(self
            .connection()
            .prepare_cached(PRUNE_SETTLED)?
            .execute([to_i64(before, CLOCK_FIELD)?])?)
    }

    /// Records that a handler of `app`'s `trigger` commissioned `session`. Whether it was new.
    pub fn record_app_commission(
        &self,
        app: AppId,
        trigger: &str,
        session: &str,
    ) -> Result<bool, AppError> {
        let recorded = self
            .connection()
            .prepare_cached(RECORD_COMMISSION)?
            .execute(params![session, app.as_bytes().as_slice(), trigger, now()?])?;
        Ok(recorded == 1)
    }

    /// Takes the commission of `end.session` and records the occurrence that reports how its
    /// turn ended, under the trigger that commissioned it and with the event `event` writes for
    /// that trigger, in one transaction. Whether the session was a commission still open.
    pub fn finish_app_commission(
        &self,
        end: &CommissionEnd<'_>,
        event: impl FnOnce(&str) -> String,
    ) -> Result<bool, AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let taken: Option<(AppId, String)> = {
            let mut statement = transaction.prepare_cached(TAKE_COMMISSION)?;
            let mut rows = statement.query([end.session])?;
            match rows.next()? {
                Some(row) => Some((id_from_row(row, 0)?, row.get(1)?)),
                None => None,
            }
        };
        let Some((installation, trigger)) = taken else {
            return Ok(false);
        };
        let trigger_paused = paused(&transaction, installation, &trigger)?;
        let detail = (end.detail).or(trigger_paused.then_some(end.paused));
        let (status, event) = match detail {
            Some(_) => (OccurrenceStatus::Skipped, None),
            None => (OccurrenceStatus::Pending, Some(event(&trigger))),
        };
        record_occurrence(
            &transaction,
            &NewOccurrence {
                installation,
                trigger: &trigger,
                kind: OccurrenceKind::Commission,
                definition: end.definition,
                key: end.session,
                scheduled_for: end.at,
                status,
                event: event.as_deref(),
                detail,
            },
            now,
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Pauses each of `triggers` of the app not paused already, and settles the occurrences of
    /// each still waiting to start a run as skipped for `detail`, in one transaction: a resume
    /// runs none of them. How many it paused.
    pub fn pause_app_triggers(
        &self,
        app: AppId,
        triggers: &[&str],
        detail: &str,
    ) -> Result<usize, AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let mut paused = 0;
        for trigger in triggers {
            let app = app.as_bytes();
            paused += transaction.prepare_cached(PAUSE)?.execute(params![
                app.as_slice(),
                trigger,
                now
            ])?;
            transaction
                .prepare_cached(SETTLE_WAITING)?
                .execute(params![app.as_slice(), trigger, detail, now])?;
        }
        transaction.commit()?;
        Ok(paused)
    }

    /// Resumes each paused trigger of `resumed`, recording its `missed` occurrence with it, in
    /// one transaction. How many were paused.
    pub fn resume_app_triggers(
        &self,
        app: AppId,
        resumed: &[Resume<'_>],
    ) -> Result<usize, AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let mut count = 0;
        for resume in resumed {
            let lifted = transaction
                .prepare_cached(RESUME)?
                .execute(params![app.as_bytes().as_slice(), resume.trigger])?;
            if lifted == 0 {
                continue;
            }
            count += 1;
            if let Some(missed) = &resume.missed {
                record_occurrence(&transaction, missed, now)?;
            }
        }
        transaction.commit()?;
        Ok(count)
    }

    pub fn app_trigger_paused(&self, app: AppId, trigger: &str) -> Result<bool, AppError> {
        paused(self.connection(), app, trigger)
    }

    /// Drops the pauses of the app's triggers but those named in `triggers`. How many went.
    pub fn retain_app_trigger_pauses(
        &self,
        app: AppId,
        triggers: &[&str],
    ) -> Result<usize, AppError> {
        Ok(self
            .connection()
            .prepare_cached(RETAIN_PAUSES)?
            .execute(params![
                app.as_bytes().as_slice(),
                json!(triggers).to_string()
            ])?)
    }

    /// What the ledger holds of each app at a glance, or of `app` alone, counting the
    /// occurrences settled as limited from `limited_since`, unix milliseconds. One grouped
    /// query each for runs, occurrences, limits, pauses and bindings.
    pub fn app_activity(
        &self,
        app: Option<AppId>,
        limited_since: u64,
    ) -> Result<HashMap<AppId, AppActivity>, AppError> {
        let connection = self.connection();
        let only = app.as_ref().map(|app| app.as_bytes().to_vec());
        let mut activity: HashMap<AppId, AppActivity> = HashMap::new();
        {
            let mut statement = connection.prepare_cached(LATEST_RUNS)?;
            let mut rows = statement.query([&only])?;
            while let Some(row) = rows.next()? {
                let run = run_from_row(row)?;
                let entry = activity.entry(run.installation).or_default();
                match run.status {
                    RunStatus::Started => entry.open = Some(run),
                    _ => entry.finished = Some(run),
                }
            }
        }
        {
            let mut statement = connection.prepare_cached(LATEST_OCCURRENCES)?;
            let mut rows = statement.query([&only])?;
            while let Some(row) = rows.next()? {
                let occurrence = occurrence_from_row(row)?;
                activity
                    .entry(id_from_row(row, 11)?)
                    .or_default()
                    .latest
                    .insert(occurrence.trigger.clone(), occurrence);
            }
        }
        {
            let mut statement = connection.prepare_cached(LATEST_LIMITED)?;
            let mut rows = statement.query(params![&only, to_i64(limited_since, CLOCK_FIELD)?])?;
            while let Some(row) = rows.next()? {
                activity
                    .entry(id_from_row(row, 0)?)
                    .or_default()
                    .limited
                    .insert(row.get(1)?, from_i64(row.get(2)?, CLOCK_FIELD)?);
            }
        }
        {
            let mut statement = connection.prepare_cached(SELECT_PAUSES)?;
            let mut rows = statement.query([&only])?;
            while let Some(row) = rows.next()? {
                activity
                    .entry(id_from_row(row, 0)?)
                    .or_default()
                    .paused
                    .insert(row.get(1)?, from_i64(row.get(2)?, PAUSED_AT_FIELD)?);
            }
        }
        let mut statement = connection.prepare_cached(SELECT_ALL_BINDINGS)?;
        let mut rows = statement.query([&only])?;
        while let Some(row) = rows.next()? {
            let binding = binding_from_row(row)?;
            activity
                .entry(id_from_row(row, 8)?)
                .or_default()
                .bindings
                .push(binding);
        }
        Ok(activity)
    }

    /// Up to `limit` of the app's occurrences, of `trigger` alone when given, the latest first,
    /// before the place `before` names when given, which holds whether or not its occurrence was
    /// pruned since.
    pub fn app_occurrences(
        &self,
        app: AppId,
        trigger: Option<&str>,
        before: Option<OccurrenceCursor>,
        limit: usize,
    ) -> Result<Vec<OccurrenceRecord>, AppError> {
        let mut statement = self.connection().prepare_cached(SELECT_OCCURRENCES)?;
        let scheduled_for = before
            .map(|cursor| to_i64(cursor.scheduled_for, SCHEDULED_FOR_FIELD))
            .transpose()?;
        let mut rows = statement.query(params![
            app.as_bytes().as_slice(),
            trigger,
            scheduled_for,
            before.map(|cursor| cursor.id),
            to_i64(limit, LIMIT_FIELD)?
        ])?;
        let mut occurrences = Vec::new();
        while let Some(row) = rows.next()? {
            occurrences.push(occurrence_from_row(row)?);
        }
        Ok(occurrences)
    }

    /// Finishes the app's run `run`, still started, as failed with `outcome`, and the trigger
    /// occurrence it ran for as failed for `detail`, in one transaction. Nothing retries either.
    pub fn dismiss_app_run(
        &self,
        app: AppId,
        run: AppRunId,
        outcome: &str,
        detail: &str,
    ) -> Result<(), AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let dismissed = transaction.prepare_cached(DISMISS_RUN)?.execute(params![
            run.as_bytes().as_slice(),
            app.as_bytes().as_slice(),
            outcome,
            now
        ])?;
        if dismissed == 0 {
            return Err(match run_state(&transaction, run)? {
                (installation, status) if installation == app => {
                    AppError::AlreadyFinished { run, status }
                }
                _ => AppError::RunNotFound(run),
            });
        }
        transaction
            .prepare_cached(DISMISS_OCCURRENCE)?
            .execute(params![run.as_bytes().as_slice(), detail, now])?;
        transaction.commit()?;
        Ok(())
    }

    /// The app's run `run`, `None` when the app has none such.
    pub fn app_run(&self, app: AppId, run: AppRunId) -> Result<Option<RunRecord>, AppError> {
        let mut statement = self.connection().prepare_cached(SELECT_RUN)?;
        let mut rows = statement.query(params![
            app.as_bytes().as_slice(),
            run.as_bytes().as_slice()
        ])?;
        rows.next()?.map(run_from_row).transpose()
    }

    /// The sessions commissioned whose first turn has not been reported, the oldest first.
    pub fn open_app_commissions(&self) -> Result<Vec<String>, AppError> {
        let mut statement = self.connection().prepare_cached(OPEN_COMMISSIONS)?;
        let sessions = statement.query_map([], |row| row.get(0))?;
        Ok(sessions.collect::<Result<_, _>>()?)
    }

    /// Records `kind` as the newest use `session` made of the app, keeping only the
    /// [`MAX_SESSION_USES`] sessions that used it last. Whether the app is installed.
    pub fn record_app_session_use(
        &self,
        app: AppId,
        session: &str,
        kind: SourceUse,
    ) -> Result<bool, AppError> {
        let now = now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let app = app.as_bytes();
        let recorded = transaction
            .prepare_cached(RECORD_SESSION_USE)?
            .execute(params![app.as_slice(), session, kind.as_str(), now])?;
        transaction
            .prepare_cached(TRIM_SESSION_USES)?
            .execute(params![app.as_slice(), MAX_SESSION_USES])?;
        transaction.commit()?;
        Ok(recorded == 1)
    }

    /// Up to `limit` sessions that called the app's tools, checked it out or published it, the
    /// one that did so last first, each by its newest use.
    pub fn app_session_users(
        &self,
        app: AppId,
        limit: usize,
    ) -> Result<Vec<SessionUser>, AppError> {
        let mut statement = self.connection().prepare_cached(SESSION_USERS)?;
        let mut rows = statement.query(params![
            app.as_bytes().as_slice(),
            to_i64(limit, LIMIT_FIELD)?
        ])?;
        let mut users = Vec::new();
        while let Some(row) = rows.next()? {
            users.push(SessionUser {
                session: row.get(0)?,
                via: parse_column(row, 1, USE_KIND_FIELD)?,
                used_at: from_i64(row.get(2)?, USED_AT_FIELD)?,
            });
        }
        Ok(users)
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
            runs.push(run_from_row(row)?);
        }
        Ok(runs)
    }
}

fn run_from_row(row: &Row<'_>) -> Result<RunRecord, AppError> {
    Ok(RunRecord {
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
        occurrence: row.get(12)?,
    })
}

fn occurrence_from_row(row: &Row<'_>) -> Result<OccurrenceRecord, AppError> {
    Ok(OccurrenceRecord {
        id: row.get(0)?,
        trigger: row.get(1)?,
        kind: parse_column(row, 2, OCCURRENCE_KIND_FIELD)?,
        key: row.get(3)?,
        scheduled_for: from_i64(row.get(4)?, SCHEDULED_FOR_FIELD)?,
        status: parse_column(row, 5, OCCURRENCE_STATUS_FIELD)?,
        detail: row.get(6)?,
        run: row
            .get::<_, Option<Vec<u8>>>(7)?
            .map(|_| id_from_row(row, 7))
            .transpose()?,
        started_at: row
            .get::<_, Option<i64>>(8)?
            .map(|at| from_i64(at, OCCURRENCE_STARTED_AT_FIELD))
            .transpose()?,
        created_at: from_i64(row.get(9)?, CLOCK_FIELD)?,
        updated_at: from_i64(row.get(10)?, CLOCK_FIELD)?,
    })
}

/// The binding of a row whose first eight columns are [`SELECT_BINDINGS`]'.
fn binding_from_row(row: &Row<'_>) -> Result<AppBinding, AppError> {
    let role: String = row.get(0)?;
    let methods: String = row.get(5)?;
    let methods = serde_json::from_str(&methods).map_err(|error| AppError::InvalidBinding {
        role: role.clone(),
        reason: error.to_string(),
    })?;
    Ok(AppBinding {
        role,
        service: row.get(1)?,
        connection: row.get(2)?,
        label: row.get(3)?,
        identity: row.get(4)?,
        methods,
        revision: row.get(6)?,
        granted_at: from_i64(row.get(7)?, GRANTED_AT_FIELD)?,
    })
}

fn paused(connection: &Connection, app: AppId, trigger: &str) -> Result<bool, AppError> {
    Ok(connection
        .prepare_cached(IS_PAUSED)?
        .query_row(params![app.as_bytes().as_slice(), trigger], |row| {
            row.get(0)
        })?)
}

fn begin_run(
    connection: &Connection,
    start: &RunStart<'_>,
    now: i64,
) -> Result<AppRunId, AppError> {
    let id = AppRunId::generate();
    let inserted = connection.prepare_cached(BEGIN_RUN)?.execute(params![
        id.as_bytes().as_slice(),
        start.installation.as_bytes().as_slice(),
        start.revision,
        start.tool,
        start.principal.as_str(),
        start.principal_id,
        start.input_digest,
        now
    ])?;
    if inserted == 0 {
        return Err(AppError::NotInstalled(start.installation));
    }
    Ok(id)
}

fn record_occurrence(
    connection: &Connection,
    occurrence: &NewOccurrence<'_>,
    now: i64,
) -> Result<bool, AppError> {
    let inserted = connection
        .prepare_cached(RECORD_OCCURRENCE)?
        .execute(params![
            occurrence.installation.as_bytes().as_slice(),
            occurrence.trigger,
            occurrence.kind.as_str(),
            occurrence.definition,
            occurrence.key,
            to_i64(occurrence.scheduled_for, SCHEDULED_FOR_FIELD)?,
            occurrence.status.as_str(),
            occurrence.event,
            occurrence.detail,
            now
        ])?;
    Ok(inserted == 1)
}

/// The runs of the trigger started inside the budget's window.
fn started_in(
    connection: &Connection,
    app: AppId,
    trigger: &str,
    budget: &Budget,
) -> Result<u64, AppError> {
    in_window(connection, COUNT_STARTED, app, trigger, budget)
}

/// What `query` counts of the trigger's occurrences between its third and fourth parameters,
/// the budget's window.
fn in_window(
    connection: &Connection,
    query: &str,
    app: AppId,
    trigger: &str,
    budget: &Budget,
) -> Result<u64, AppError> {
    count(
        connection,
        query,
        params![
            app.as_bytes().as_slice(),
            trigger,
            to_i64(budget.now.saturating_sub(budget.window_ms), CLOCK_FIELD)?,
            to_i64(budget.now, CLOCK_FIELD)?
        ],
    )
}

fn count(connection: &Connection, query: &str, params: impl Params) -> Result<u64, AppError> {
    let count: i64 = connection
        .prepare_cached(query)?
        .query_row(params, |row| row.get(0))?;
    Ok(from_i64(count, LIMIT_FIELD)?)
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
        activity_clock: from_i64(row.get(6)?, ACTIVITY_CLOCK_FIELD)?,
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
    use crate::spaces::limits::Limits;
    use crate::spaces::{ALL_SPACES, Access, GENERAL, NewSpace};

    const NAME: &str = "weather";
    const OTHER_NAME: &str = "notes";
    const HOME: &str = "Home";
    const GUEST: &str = "Guest";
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
    const EVENT: &str = r#"{"scheduled_for":"2026-01-01T00:00:00Z"}"#;
    const OCCURRENCE_KEY: &str = "2026-01-01T00:00:00Z";
    const OTHER_OCCURRENCE_KEY: &str = "2026-01-01T01:00:00Z";
    const HOLDER: &str = "serve-1";
    const OTHER_HOLDER: &str = "serve-2";
    const LEASE_MS: u64 = 60_000;
    const MAX_ATTEMPTS: u32 = 2;
    const AT: u64 = 1_000_000;
    const RECORDED_ONCE: &str = "an occurrence must be recorded once per trigger and key";
    const LEASE_STATE: &str = "a lease must hold until it expires, then free the occurrence";
    const NEVER_RETRIED: &str = "an occurrence whose run started must never be claimed again";
    const RECEIPT_ATOMIC: &str = "the occurrence must settle with the run that applied its writes";
    const DEFINITION: &str = "sha256:definition";
    const OTHER_TRIGGER: &str = "nightly";
    const HOOK: &str = "pushed";
    const PENDING_KEY: &str = "2026-01-01T02:00:00Z";
    const WINDOW_MS: u64 = 3_600_000;
    const LIMITED_DETAIL: &str = "the trigger started its runs for the hour";
    const HELD_BACK_DETAIL: &str = "Needs setup: mcp role issues: server linear is disabled";
    const SKIPPED_DETAIL: &str = "the trigger changed";
    const LEASE_HELD_BY_OTHER: &str =
        "a holder whose lease ran out must neither start nor settle the occurrence";
    const EXHAUSTED_FILL: &str = "a claim whose rows all failed still read a full batch";
    const HALF_APPLIED: &str =
        "a finish that failed must leave the run and its occurrence started and no state written";
    const HALF_OPEN: &str = "a run a whole window ago no longer counts against the budget";
    const PRUNED: &str = "pruning must delete only settled schedule occurrences before the latest";
    const SESSION: &str = "01j2jxsb4pex5vsjsg42ctg1bz";
    const OTHER_SESSION: &str = "01j2jxsb4pex5vsjsg42ctg1c0";
    const THIRD_SESSION: &str = "01j2jxsb4pex5vsjsg42ctg1c1";
    const SESSION_USERS_ORDER: &str = "each session must list once by its newest call, checkout \
         or publish, newest first, and runs a trigger started must not count";
    const SESSION_USERS_TIE: &str =
        "a session's uses at the same time must name a publish, then a checkout, then a run";
    const SESSION_USES_CAPPED: &str =
        "an app must forget the sessions that used its source least recently past its cap";
    const UNDER_ITS_TRIGGER: &str =
        "a commission's end must run under the trigger that commissioned it, outside its schedule";
    const REPORTED_ONCE: &str = "a commission's end must be reported once";
    const PAUSED_DETAIL: &str = "the trigger was paused";
    const APP_PAUSED_DETAIL: &str = "nothing of the app runs";
    const PAUSE_SKIPS: &str = "an occurrence of a paused trigger must settle as skipped, saying so";
    const PAUSE_SETTLES: &str =
        "a pause must settle what waits to run and record nothing new, so a resume runs none of it";
    const PAUSED_BUDGETED: &str =
        "deliveries skipped while paused must count against the trigger's budget";
    const LAST_FINISHED: &str = "the newest finished run must be the one that finished last";
    const OVERTAKEN: &str =
        "a run left started that a later finished run overtook must not be open";
    const CURSOR_HOLDS: &str = "a page must continue from its cursor after its occurrence went";
    const FRESH_INSTALL: &str = "installing afresh must leave nothing of an earlier installation";
    const DISMISSED_DETAIL: &str = "dismissed";
    const DISMISSED: &str =
        "a dismissed run must fail with its outcome, settle its occurrence, and dismiss once";
    const RESUMED_ONCE: &str = "a resume must lift the pause once and record its missed occurrence";
    const PAUSES_FOLLOW_TRIGGERS: &str = "a publish must keep only the pauses of triggers it keeps";
    const ACTIVITY_GLANCE: &str =
        "activity must name the newest finished and open runs and each trigger's latest occurrence";
    const CLOCK_MOVES: &str = "the activity clock must move with every change the page shows";
    const OCCURRENCES_PAGED: &str = "a trigger's occurrences must page newest first";
    const FAIL_RECEIPT: &str = "CREATE TEMP TRIGGER fail_receipt BEFORE UPDATE OF status ON main.app_occurrences \
         WHEN NEW.status = 'completed' BEGIN SELECT RAISE(ABORT, 'injected'); END;";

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

    fn occurrence(app: AppId, key: &str, scheduled_for: u64) -> NewOccurrence<'_> {
        NewOccurrence {
            installation: app,
            trigger: TRIGGER,
            kind: OccurrenceKind::Schedule,
            definition: DEFINITION,
            key,
            scheduled_for,
            status: OccurrenceStatus::Pending,
            event: Some(EVENT),
            detail: None,
        }
    }

    fn terms(holder: &str, now: u64) -> LeaseTerms<'_> {
        LeaseTerms {
            holder,
            now,
            lease_ms: LEASE_MS,
            max_attempts: MAX_ATTEMPTS,
        }
    }

    fn start(app: AppId) -> RunStart<'static> {
        RunStart {
            installation: app,
            revision: REVISION,
            tool: TRIGGER,
            principal: Principal::Trigger,
            principal_id: Some(TRIGGER),
            input_digest: None,
        }
    }

    fn budget(now: u64, runs: u32) -> Budget {
        Budget {
            now,
            window_ms: WINDOW_MS,
            runs,
        }
    }

    fn trigger_start(occurrence: i64, holder: &str, now: u64, runs: u32) -> TriggerStart<'_> {
        TriggerStart {
            occurrence,
            holder,
            budget: budget(now, runs),
            limited: LIMITED_DETAIL,
            paused: PAUSED_DETAIL,
            held_back: None,
        }
    }

    fn occurrence_detail(database: &SessionDatabase, app: AppId, key: &str) -> Option<String> {
        database
            .app_occurrences(app, None, None, PAGE)
            .unwrap()
            .into_iter()
            .find(|record| record.key == key)
            .unwrap()
            .detail
    }

    #[test]
    fn an_occurrence_held_back_to_wait_stays_leased_and_spends_no_attempt() {
        let (_temp, database, app) = installed();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        let held_back = |now| {
            let claimed = claim(&database, HOLDER, now);
            let mut start = trigger_start(claimed[0].id, HOLDER, now, 1);
            start.held_back = Some(HeldBack {
                detail: HELD_BACK_DETAIL,
                wait: true,
            });
            database
                .begin_app_trigger_run(self::start(app), &start)
                .unwrap()
        };

        for attempt in 0..=MAX_ATTEMPTS {
            let now = AT + u64::from(attempt) * (LEASE_MS + 1);
            assert_eq!(held_back(now), Started::Waiting);
            assert!(claim(&database, HOLDER, now).is_empty(), "{LEASE_STATE}");
        }

        assert_eq!(
            status_of(&database, app, OCCURRENCE_KEY),
            OccurrenceStatus::Leased
        );
        assert_eq!(
            occurrence_detail(&database, app, OCCURRENCE_KEY).as_deref(),
            Some(HELD_BACK_DETAIL)
        );
        let later = AT + u64::from(MAX_ATTEMPTS) * (LEASE_MS + 1) + 1;
        assert!(claim(&database, HOLDER, later).is_empty(), "{LEASE_STATE}");
        assert_eq!(
            database
                .release_held_back_app_occurrences(HOLDER, later)
                .unwrap(),
            1
        );
        let claimed = claim(&database, HOLDER, later);
        assert_eq!(claimed.len(), 1);
        assert_eq!(occurrence_detail(&database, app, OCCURRENCE_KEY), None);
    }

    #[test]
    fn an_occurrence_held_back_without_waiting_settles_as_refused() {
        let (_temp, database, app) = installed();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        let claimed = claim(&database, HOLDER, AT);
        let mut start = trigger_start(claimed[0].id, HOLDER, AT, 1);
        start.held_back = Some(HeldBack {
            detail: HELD_BACK_DETAIL,
            wait: false,
        });

        let started = database
            .begin_app_trigger_run(self::start(app), &start)
            .unwrap();

        assert_eq!(started, Started::Refused);
        assert_eq!(
            status_of(&database, app, OCCURRENCE_KEY),
            OccurrenceStatus::Refused
        );
        assert!(claim(&database, HOLDER, AT + LEASE_MS + 1).is_empty());
    }

    fn claim(database: &SessionDatabase, holder: &str, now: u64) -> Vec<ClaimedOccurrence> {
        database
            .claim_app_occurrences(&terms(holder, now), PAGE)
            .unwrap()
            .occurrences
    }

    /// Records the occurrence `key` and starts its run at `now`.
    fn started(database: &SessionDatabase, app: AppId, key: &str, now: u64) -> Started {
        database
            .record_app_occurrence(occurrence(app, key, now))
            .unwrap();
        let claimed = claim(database, HOLDER, now);
        database
            .begin_app_trigger_run(start(app), &trigger_start(claimed[0].id, HOLDER, now, 1))
            .unwrap()
    }

    fn status_of(database: &SessionDatabase, app: AppId, key: &str) -> OccurrenceStatus {
        database
            .app_occurrences(app, None, None, PAGE)
            .unwrap()
            .into_iter()
            .find(|record| record.key == key)
            .unwrap()
            .status
    }

    #[test]
    fn an_occurrence_is_recorded_once_per_key() {
        let (_temp, database, app) = installed();

        let first = database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        let again = database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();

        assert_eq!((first, again), (true, false), "{RECORDED_ONCE}");
        assert_eq!(
            database
                .app_occurrences(app, None, None, PAGE)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            database.app_occurrence_cursor(app, TRIGGER).unwrap(),
            Some(AT)
        );
    }

    #[test_case(LEASE_MS - 1, 0 ; "held")]
    #[test_case(LEASE_MS, 1 ; "expired")]
    fn a_lease_holds_until_it_expires(elapsed: u64, reclaimed: usize) {
        let (_temp, database, app) = installed();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        let claimed = claim(&database, HOLDER, AT);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].event.as_deref(), Some(EVENT));
        assert_eq!(claimed[0].definition, DEFINITION);

        let again = claim(&database, OTHER_HOLDER, AT + elapsed);

        assert_eq!(again.len(), reclaimed, "{LEASE_STATE}");
    }

    #[test]
    fn a_lease_lost_to_another_holder_starts_no_run_and_settles_nothing() {
        let (_temp, database, app) = installed();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        let claimed = claim(&database, HOLDER, AT);
        claim(&database, OTHER_HOLDER, AT + LEASE_MS);

        let error = database
            .begin_app_trigger_run(start(app), &trigger_start(claimed[0].id, HOLDER, AT, 1))
            .unwrap_err();
        let settled = database
            .settle_app_occurrence(
                claimed[0].id,
                HOLDER,
                OccurrenceStatus::Skipped,
                SKIPPED_DETAIL,
            )
            .unwrap();

        assert!(
            matches!(error, AppError::LeaseLost(id) if id == claimed[0].id),
            "{error}"
        );
        assert!(!settled, "{LEASE_HELD_BY_OTHER}");
        assert_eq!(
            status_of(&database, app, OCCURRENCE_KEY),
            OccurrenceStatus::Leased,
            "{LEASE_HELD_BY_OTHER}"
        );
        assert!(database.app_runs(app, None, PAGE).unwrap().is_empty());
    }

    #[test]
    fn an_occurrence_leased_too_often_fails() {
        let (_temp, database, app) = installed();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        for attempt in 0..u64::from(MAX_ATTEMPTS) {
            assert_eq!(claim(&database, HOLDER, AT + attempt * LEASE_MS).len(), 1);
        }

        let claimed = database
            .claim_app_occurrences(&terms(HOLDER, AT + u64::from(MAX_ATTEMPTS) * LEASE_MS), 1)
            .unwrap();

        assert!(claimed.occurrences.is_empty());
        assert!(claimed.full, "{EXHAUSTED_FILL}");
        let record = database
            .app_occurrences(app, None, None, PAGE)
            .unwrap()
            .remove(0);
        assert_eq!(record.status, OccurrenceStatus::Failed);
        assert_eq!(record.detail.as_deref(), Some(LEASES_EXHAUSTED));
    }

    #[test]
    fn an_occurrence_whose_run_started_is_never_claimed_again() {
        let (temp, database, app) = installed();
        let Started::Run(run) = started(&database, app, OCCURRENCE_KEY, AT) else {
            panic!("the first run must start");
        };
        drop(database);

        let reopened = open(&temp);
        let again = claim(&reopened, OTHER_HOLDER, AT + 10 * LEASE_MS);

        assert!(again.is_empty(), "{NEVER_RETRIED}");
        assert_eq!(
            status_of(&reopened, app, OCCURRENCE_KEY),
            OccurrenceStatus::Started
        );
        let newest = reopened.app_runs(app, None, 1).unwrap().remove(0);
        assert_eq!(
            (newest.id, newest.status, newest.occurrence.as_deref()),
            (run, RunStatus::Started, Some(OCCURRENCE_KEY)),
            "{NEVER_RETRIED}"
        );
    }

    #[test_case(Vec::new(), OccurrenceStatus::Completed, Some(entry(VALUE, 1)) ; "applied")]
    #[test_case(vec![put(OTHER_KEY, OTHER_VALUE, Expect::Revision(9))], OccurrenceStatus::Failed, None ; "refused")]
    fn the_receipt_commits_with_the_runs_state(
        extra: Vec<StateWrite>,
        receipt: OccurrenceStatus,
        stored: Option<StateEntry>,
    ) {
        let (_temp, database, app) = installed();
        let Started::Run(run) = started(&database, app, OCCURRENCE_KEY, AT) else {
            panic!("the run must start");
        };
        let mut writes = vec![put(KEY, VALUE, Expect::Any)];
        writes.extend(extra);

        database
            .finish_app_run(run, completed(writes), LIMIT)
            .unwrap();

        assert_eq!(
            status_of(&database, app, OCCURRENCE_KEY),
            receipt,
            "{RECEIPT_ATOMIC}"
        );
        assert_eq!(
            database.app_state_get(app, KEY).unwrap(),
            stored,
            "{RECEIPT_ATOMIC}"
        );
    }

    #[test]
    fn a_finish_that_fails_before_its_commit_leaves_neither_writes_nor_receipt() {
        let (temp, database, app) = installed();
        let Started::Run(run) = started(&database, app, OCCURRENCE_KEY, AT) else {
            panic!("the run must start");
        };
        database.connection().execute_batch(FAIL_RECEIPT).unwrap();

        let finished =
            database.finish_app_run(run, completed(vec![put(KEY, VALUE, Expect::Any)]), LIMIT);
        drop(database);

        assert!(finished.is_err());
        let reopened = open(&temp);
        assert_eq!(
            reopened.app_state_get(app, KEY).unwrap(),
            None,
            "{HALF_APPLIED}"
        );
        assert_eq!(
            status_of(&reopened, app, OCCURRENCE_KEY),
            OccurrenceStatus::Started,
            "{HALF_APPLIED}"
        );
        let newest = reopened.app_runs(app, None, 1).unwrap().remove(0);
        assert_eq!(newest.status, RunStatus::Started, "{HALF_APPLIED}");
    }

    #[test_case(0 ; "at_once")]
    #[test_case(WINDOW_MS - 1 ; "just_inside_the_window")]
    fn a_start_past_the_budget_settles_as_limited(elapsed: u64) {
        let (_temp, database, app) = installed();
        started(&database, app, OCCURRENCE_KEY, AT);
        database
            .record_app_occurrence(occurrence(app, OTHER_OCCURRENCE_KEY, AT + elapsed))
            .unwrap();
        let claimed = claim(&database, HOLDER, AT + elapsed);

        let second = database
            .begin_app_trigger_run(
                start(app),
                &trigger_start(claimed[0].id, HOLDER, AT + elapsed, 1),
            )
            .unwrap();

        assert_eq!(second, Started::Limited);
        assert_eq!(
            status_of(&database, app, OTHER_OCCURRENCE_KEY),
            OccurrenceStatus::Limited
        );
        let record = database
            .app_occurrences(app, None, None, PAGE)
            .unwrap()
            .into_iter()
            .find(|record| record.key == OTHER_OCCURRENCE_KEY)
            .unwrap();
        assert_eq!(record.detail.as_deref(), Some(LIMITED_DETAIL));
    }

    #[test]
    fn a_start_a_whole_window_later_runs() {
        let (_temp, database, app) = installed();
        started(&database, app, OCCURRENCE_KEY, AT);

        let second = started(&database, app, OTHER_OCCURRENCE_KEY, AT + WINDOW_MS);

        assert!(matches!(second, Started::Run(_)), "{HALF_OPEN}");
    }

    fn delivery(app: AppId, key: &str) -> NewOccurrence<'_> {
        NewOccurrence {
            kind: OccurrenceKind::Webhook,
            ..occurrence(app, key, AT)
        }
    }

    #[test]
    fn a_duplicate_delivery_is_a_duplicate_even_past_the_budget() {
        let (_temp, database, app) = installed();
        let first = database
            .admit_app_delivery(delivery(app, OCCURRENCE_KEY), &budget(AT, 1), PAUSED_DETAIL)
            .unwrap();

        let again = database
            .admit_app_delivery(delivery(app, OCCURRENCE_KEY), &budget(AT, 1), PAUSED_DETAIL)
            .unwrap();
        let other = database
            .admit_app_delivery(
                delivery(app, OTHER_OCCURRENCE_KEY),
                &budget(AT, 1),
                PAUSED_DETAIL,
            )
            .unwrap();

        assert_eq!(
            (first, again, other),
            (
                Admission::Accepted,
                Admission::Duplicate,
                Admission::Limited
            )
        );
        assert_eq!(
            database
                .app_occurrences(app, None, None, PAGE)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn pruning_keeps_the_latest_schedule_occurrence_and_every_delivery() {
        let (_temp, database, app) = installed();
        for (key, at, status) in [
            (OCCURRENCE_KEY, AT, OccurrenceStatus::Skipped),
            (OTHER_OCCURRENCE_KEY, AT + 1, OccurrenceStatus::Skipped),
            (PENDING_KEY, AT + 2, OccurrenceStatus::Pending),
        ] {
            database
                .record_app_occurrence(NewOccurrence {
                    status,
                    trigger: OTHER_TRIGGER,
                    ..occurrence(app, key, at)
                })
                .unwrap();
        }
        database
            .record_app_occurrence(NewOccurrence {
                status: OccurrenceStatus::Skipped,
                ..occurrence(app, OCCURRENCE_KEY, AT)
            })
            .unwrap();
        database
            .record_app_occurrence(NewOccurrence {
                trigger: HOOK,
                status: OccurrenceStatus::Skipped,
                ..delivery(app, OCCURRENCE_KEY)
            })
            .unwrap();

        let pruned = database.prune_app_occurrences(AT + WINDOW_MS).unwrap();

        assert_eq!(pruned, 2, "{PRUNED}");
        let mut kept: Vec<(String, String)> = database
            .app_occurrences(app, None, None, PAGE)
            .unwrap()
            .into_iter()
            .map(|record| (record.trigger, record.key))
            .collect();
        kept.sort();
        assert_eq!(
            kept,
            [
                (TRIGGER.to_owned(), OCCURRENCE_KEY.to_owned()),
                (OTHER_TRIGGER.to_owned(), PENDING_KEY.to_owned()),
                (HOOK.to_owned(), OCCURRENCE_KEY.to_owned()),
            ],
            "{PRUNED}"
        );
    }

    #[test]
    fn a_commission_reports_its_end_once_with_the_trigger_that_opened_it() {
        let (_temp, database, app) = installed();
        assert!(
            database
                .record_app_commission(app, TRIGGER, SESSION)
                .unwrap()
        );
        assert_eq!(database.open_app_commissions().unwrap(), [SESSION]);
        let end = CommissionEnd {
            session: SESSION,
            definition: DEFINITION,
            at: AT,
            detail: None,
            paused: PAUSED_DETAIL,
        };

        let reported = database
            .finish_app_commission(&end, |trigger| format!("{{\"trigger\":\"{trigger}\"}}"))
            .unwrap();
        let again = database
            .finish_app_commission(&end, |_| unreachable!("{REPORTED_ONCE}"))
            .unwrap();

        assert!(reported);
        assert!(!again, "{REPORTED_ONCE}");
        assert!(database.open_app_commissions().unwrap().is_empty());
        let claimed = claim(&database, HOLDER, AT);
        assert_eq!(claimed.len(), 1, "{REPORTED_ONCE}");
        assert_eq!(claimed[0].kind, OccurrenceKind::Commission);
        assert_eq!(claimed[0].trigger, TRIGGER, "{UNDER_ITS_TRIGGER}");
        assert_eq!(claimed[0].key, SESSION);
        assert_eq!(
            claimed[0].event.as_deref(),
            Some(format!("{{\"trigger\":\"{TRIGGER}\"}}").as_str())
        );
    }

    #[test]
    fn a_commissions_end_counts_against_its_trigger_and_leaves_its_schedule_alone() {
        let (_temp, database, app) = installed();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        database
            .record_app_commission(app, TRIGGER, SESSION)
            .unwrap();
        let end = CommissionEnd {
            session: SESSION,
            definition: DEFINITION,
            at: AT + WINDOW_MS,
            detail: None,
            paused: PAUSED_DETAIL,
        };
        database
            .finish_app_commission(&end, |trigger| format!("{{\"trigger\":\"{trigger}\"}}"))
            .unwrap();

        assert_eq!(
            database.app_occurrence_cursor(app, TRIGGER).unwrap(),
            Some(AT),
            "{UNDER_ITS_TRIGGER}"
        );
        let claimed = claim(&database, HOLDER, AT + WINDOW_MS);
        let finished = claimed
            .iter()
            .find(|occurrence| occurrence.kind == OccurrenceKind::Commission)
            .expect(UNDER_ITS_TRIGGER);
        assert_eq!(finished.trigger, TRIGGER, "{UNDER_ITS_TRIGGER}");
    }

    #[test]
    fn uninstalling_drops_the_apps_open_commissions() {
        let (_temp, database, app) = installed();
        database
            .record_app_commission(app, TRIGGER, SESSION)
            .unwrap();

        database.uninstall_app(app).unwrap();

        assert!(
            database.open_app_commissions().unwrap().is_empty(),
            "{CASCADE}"
        );
    }

    fn record_of(database: &SessionDatabase, app: AppId, key: &str) -> OccurrenceRecord {
        database
            .app_occurrences(app, None, None, PAGE)
            .unwrap()
            .into_iter()
            .find(|record| record.key == key)
            .unwrap()
    }

    fn activity(database: &SessionDatabase, app: AppId) -> AppActivity {
        database
            .app_activity(Some(app), 0)
            .unwrap()
            .remove(&app)
            .unwrap_or_default()
    }

    #[test]
    fn a_paused_trigger_settles_its_leased_occurrence_as_skipped() {
        let (_temp, database, app) = installed();
        database
            .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
            .unwrap();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        let claimed = claim(&database, HOLDER, AT);

        let started = database
            .begin_app_trigger_run(start(app), &trigger_start(claimed[0].id, HOLDER, AT, 1))
            .unwrap();

        assert_eq!(started, Started::Paused, "{PAUSE_SKIPS}");
        let record = record_of(&database, app, OCCURRENCE_KEY);
        assert_eq!(
            (record.status, record.detail.as_deref()),
            (OccurrenceStatus::Skipped, Some(PAUSED_DETAIL)),
            "{PAUSE_SKIPS}"
        );
        assert!(database.app_runs(app, None, PAGE).unwrap().is_empty());
    }

    #[test]
    fn a_pause_settles_what_waits_so_a_resume_runs_none_of_it() {
        let (_temp, database, app) = installed();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        let claimed = claim(&database, HOLDER, AT);
        database
            .record_app_occurrence(occurrence(app, OTHER_OCCURRENCE_KEY, AT + 1))
            .unwrap();
        database
            .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
            .unwrap();
        database
            .resume_app_triggers(
                app,
                &[Resume {
                    trigger: TRIGGER,
                    missed: None,
                }],
            )
            .unwrap();

        let started = database
            .begin_app_trigger_run(start(app), &trigger_start(claimed[0].id, HOLDER, AT, 1));

        assert!(
            matches!(started, Err(AppError::LeaseLost(_))),
            "{PAUSE_SETTLES}"
        );
        assert!(
            claim(&database, HOLDER, AT + LEASE_MS).is_empty(),
            "{PAUSE_SETTLES}"
        );
        for key in [OCCURRENCE_KEY, OTHER_OCCURRENCE_KEY] {
            let record = record_of(&database, app, key);
            assert_eq!(
                (record.status, record.detail.as_deref()),
                (OccurrenceStatus::Skipped, Some(PAUSED_DETAIL)),
                "{PAUSE_SETTLES}"
            );
        }
        assert!(database.app_runs(app, None, PAGE).unwrap().is_empty());
    }

    #[test]
    fn a_schedule_pass_records_nothing_while_its_trigger_is_paused() {
        let (_temp, database, app) = installed();
        database
            .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
            .unwrap();

        let recorded = database
            .record_app_schedule(app, TRIGGER, &[occurrence(app, OCCURRENCE_KEY, AT)])
            .unwrap();

        assert!(!recorded, "{PAUSE_SETTLES}");
        assert!(
            database
                .app_occurrences(app, None, None, PAGE)
                .unwrap()
                .is_empty(),
            "{PAUSE_SETTLES}"
        );
    }

    /// Offers a delivery that comes with the reason `app_paused`, or whose trigger is paused
    /// without one.
    fn admit_paused(
        database: &SessionDatabase,
        app: AppId,
        key: &str,
        app_paused: Option<&str>,
    ) -> Admission {
        if app_paused.is_none() {
            database
                .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
                .unwrap();
        }
        let delivery = NewOccurrence {
            detail: app_paused,
            ..delivery(app, key)
        };
        database
            .admit_app_delivery(delivery, &budget(AT, 1), PAUSED_DETAIL)
            .unwrap()
    }

    #[test_case(None; "of_its_trigger")]
    #[test_case(Some(APP_PAUSED_DETAIL); "of_its_app")]
    fn deliveries_during_a_pause_stop_recording_past_the_budget(app_paused: Option<&str>) {
        let (_temp, database, app) = installed();

        let admitted = [OCCURRENCE_KEY, OTHER_OCCURRENCE_KEY]
            .map(|key| admit_paused(&database, app, key, app_paused));

        assert_eq!(
            admitted,
            [Admission::Paused, Admission::Limited],
            "{PAUSED_BUDGETED}"
        );
        assert_eq!(
            database
                .app_occurrences(app, None, None, PAGE)
                .unwrap()
                .len(),
            1,
            "{PAUSED_BUDGETED}"
        );
    }

    #[test_case(None, PAUSED_DETAIL; "of_its_trigger")]
    #[test_case(Some(APP_PAUSED_DETAIL), APP_PAUSED_DETAIL; "of_its_app")]
    fn a_delivery_during_a_pause_is_recorded_as_skipped_once(
        app_paused: Option<&str>,
        reason: &str,
    ) {
        let (_temp, database, app) = installed();

        let first = admit_paused(&database, app, OCCURRENCE_KEY, app_paused);
        let replay = admit_paused(&database, app, OCCURRENCE_KEY, app_paused);

        assert_eq!((first, replay), (Admission::Paused, Admission::Duplicate));
        let record = record_of(&database, app, OCCURRENCE_KEY);
        assert_eq!(
            (record.status, record.detail.as_deref()),
            (OccurrenceStatus::Skipped, Some(reason)),
            "{PAUSE_SKIPS}"
        );
        assert!(claim(&database, HOLDER, AT).is_empty(), "{PAUSE_SKIPS}");
    }

    #[test_case(None, PAUSED_DETAIL; "of_its_trigger")]
    #[test_case(Some(APP_PAUSED_DETAIL), APP_PAUSED_DETAIL; "of_its_app")]
    fn a_commission_ending_during_a_pause_is_recorded_as_skipped(
        app_paused: Option<&str>,
        reason: &str,
    ) {
        let (_temp, database, app) = installed();
        database
            .record_app_commission(app, TRIGGER, SESSION)
            .unwrap();
        if app_paused.is_none() {
            database
                .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
                .unwrap();
        }
        let end = CommissionEnd {
            session: SESSION,
            definition: DEFINITION,
            at: AT,
            detail: app_paused,
            paused: PAUSED_DETAIL,
        };

        let reported = database
            .finish_app_commission(&end, |_| unreachable!("{PAUSE_SKIPS}"))
            .unwrap();

        assert!(reported);
        let record = record_of(&database, app, SESSION);
        assert_eq!(
            (record.status, record.detail.as_deref()),
            (OccurrenceStatus::Skipped, Some(reason)),
            "{PAUSE_SKIPS}"
        );
        assert!(claim(&database, HOLDER, AT).is_empty(), "{PAUSE_SKIPS}");
    }

    #[test]
    fn a_resume_lifts_the_pause_once_and_records_what_it_missed() {
        let (_temp, database, app) = installed();
        assert_eq!(
            database
                .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
                .unwrap(),
            1
        );
        assert_eq!(
            database
                .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
                .unwrap(),
            0
        );
        let missed = NewOccurrence {
            status: OccurrenceStatus::Skipped,
            event: None,
            detail: Some(PAUSED_DETAIL),
            ..occurrence(app, OCCURRENCE_KEY, AT)
        };
        let resume = [Resume {
            trigger: TRIGGER,
            missed: Some(missed),
        }];

        let first = database.resume_app_triggers(app, &resume).unwrap();
        let again = database.resume_app_triggers(app, &resume).unwrap();

        assert_eq!((first, again), (1, 0), "{RESUMED_ONCE}");
        assert!(activity(&database, app).paused.is_empty(), "{RESUMED_ONCE}");
        assert_eq!(
            database.app_occurrence_cursor(app, TRIGGER).unwrap(),
            Some(AT),
            "{RESUMED_ONCE}"
        );
        assert_eq!(
            database
                .app_occurrences(app, None, None, PAGE)
                .unwrap()
                .len(),
            1,
            "{RESUMED_ONCE}"
        );
    }

    #[test]
    fn retaining_pauses_drops_those_of_triggers_gone() {
        let (_temp, database, app) = installed();
        database
            .pause_app_triggers(app, &[TRIGGER, OTHER_TRIGGER], PAUSED_DETAIL)
            .unwrap();

        let dropped = database.retain_app_trigger_pauses(app, &[TRIGGER]).unwrap();

        assert_eq!(dropped, 1, "{PAUSES_FOLLOW_TRIGGERS}");
        let kept: Vec<String> = activity(&database, app).paused.into_keys().collect();
        assert_eq!(kept, [TRIGGER], "{PAUSES_FOLLOW_TRIGGERS}");
    }

    #[test]
    fn activity_names_the_newest_runs_and_each_triggers_latest_occurrence() {
        let (_temp, database, app) = installed();
        let other = database.install_app(OTHER_NAME).unwrap();
        let finished = begin(&database, app);
        database
            .finish_app_run(finished, completed(Vec::new()), LIMIT)
            .unwrap();
        let open = begin(&database, app);
        database
            .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
            .unwrap();
        database
            .record_app_occurrence(NewOccurrence {
                status: OccurrenceStatus::Skipped,
                ..occurrence(app, OCCURRENCE_KEY, AT)
            })
            .unwrap();
        database
            .record_app_occurrence(occurrence(app, OTHER_OCCURRENCE_KEY, AT + 1))
            .unwrap();
        database
            .record_app_occurrence(NewOccurrence {
                trigger: OTHER_TRIGGER,
                status: OccurrenceStatus::Limited,
                ..occurrence(app, OCCURRENCE_KEY, AT)
            })
            .unwrap();
        database
            .set_app_bindings(app, &[binding(ROLE, &[GET])])
            .unwrap();

        let all = database.app_activity(None, 0).unwrap();

        let glance = &all[&app];
        assert_eq!(
            glance.finished.as_ref().map(|run| (run.id, run.status)),
            Some((finished, RunStatus::Completed)),
            "{ACTIVITY_GLANCE}"
        );
        assert_eq!(
            glance.open.as_ref().map(|run| run.id),
            Some(open),
            "{ACTIVITY_GLANCE}"
        );
        assert_eq!(
            glance.latest[TRIGGER].key, OCCURRENCE_KEY,
            "a pending occurrence has not left the queue"
        );
        assert_eq!(
            glance.latest[OTHER_TRIGGER].status,
            OccurrenceStatus::Limited
        );
        assert!(
            glance.limited.contains_key(OTHER_TRIGGER),
            "{ACTIVITY_GLANCE}"
        );
        assert!(glance.paused.contains_key(TRIGGER), "{ACTIVITY_GLANCE}");
        assert_eq!(glance.bindings.len(), 1, "{ACTIVITY_GLANCE}");
        assert!(!all.contains_key(&other), "{ACTIVITY_GLANCE}");
    }

    #[test]
    fn the_activity_clock_moves_with_runs_occurrences_bindings_and_pauses() {
        let (_temp, database, app) = installed();
        let clock = |database: &SessionDatabase| {
            database
                .app_installation(NAME)
                .unwrap()
                .unwrap()
                .activity_clock
        };
        let mut seen = clock(&database);
        let mut moved = |database: &SessionDatabase, change: &str| {
            let now = clock(database);
            assert!(now > seen, "{CLOCK_MOVES}: {change}");
            seen = now;
        };

        let run = begin(&database, app);
        moved(&database, "a run began");
        database
            .finish_app_run(run, completed(Vec::new()), LIMIT)
            .unwrap();
        moved(&database, "a run finished");
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        moved(&database, "an occurrence was recorded");
        claim(&database, HOLDER, AT);
        moved(&database, "an occurrence was leased");
        database
            .set_app_bindings(app, &[binding(ROLE, &[GET])])
            .unwrap();
        moved(&database, "a role was bound");
        database
            .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
            .unwrap();
        moved(&database, "a trigger was paused");
        database
            .resume_app_triggers(
                app,
                &[Resume {
                    trigger: TRIGGER,
                    missed: None,
                }],
            )
            .unwrap();
        moved(&database, "a trigger was resumed");
    }

    #[test]
    fn a_triggers_occurrences_page_newest_first() {
        let (_temp, database, app) = installed();
        for (key, at) in [
            (OCCURRENCE_KEY, AT),
            (OTHER_OCCURRENCE_KEY, AT + 1),
            (PENDING_KEY, AT + 2),
        ] {
            database
                .record_app_occurrence(occurrence(app, key, at))
                .unwrap();
        }
        database
            .record_app_occurrence(NewOccurrence {
                trigger: OTHER_TRIGGER,
                ..occurrence(app, OCCURRENCE_KEY, AT + 3)
            })
            .unwrap();
        let keys = |records: Vec<OccurrenceRecord>| -> Vec<String> {
            records.into_iter().map(|record| record.key).collect()
        };

        let first = database
            .app_occurrences(app, Some(TRIGGER), None, 2)
            .unwrap();
        let cursor = OccurrenceCursor::from(&first[1]);
        database
            .connection()
            .execute("DELETE FROM app_occurrences WHERE id = ?1", [cursor.id])
            .unwrap();
        let rest = database
            .app_occurrences(app, Some(TRIGGER), Some(cursor), PAGE)
            .unwrap();

        assert_eq!(
            keys(first),
            [PENDING_KEY, OTHER_OCCURRENCE_KEY],
            "{OCCURRENCES_PAGED}"
        );
        assert_eq!(keys(rest), [OCCURRENCE_KEY], "{CURSOR_HOLDS}");
        assert_eq!(
            cursor.to_string().parse::<OccurrenceCursor>(),
            Ok(cursor),
            "{CURSOR_HOLDS}"
        );
    }

    #[test]
    fn uninstalling_drops_the_apps_pauses() {
        let (_temp, database, app) = installed();
        database
            .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
            .unwrap();

        database.uninstall_app(app).unwrap();

        assert!(
            database.app_activity(None, 0).unwrap().is_empty(),
            "{CASCADE}"
        );
    }

    fn timed(database: &SessionDatabase, run: AppRunId, started_at: u64, finished_at: Option<u64>) {
        database
            .connection()
            .execute(
                "UPDATE app_runs SET started_at = ?2, finished_at = ?3 WHERE id = ?1",
                params![
                    run.as_bytes().as_slice(),
                    to_i64(started_at, STARTED_AT_FIELD).unwrap(),
                    finished_at.map(|at| to_i64(at, FINISHED_AT_FIELD).unwrap())
                ],
            )
            .unwrap();
    }

    #[test]
    fn the_newest_finished_run_is_the_one_that_finished_last() {
        let (_temp, database, app) = installed();
        let long = begin(&database, app);
        let short = begin(&database, app);
        for run in [short, long] {
            database
                .finish_app_run(run, completed(Vec::new()), LIMIT)
                .unwrap();
        }
        timed(&database, long, AT, Some(AT + 2));
        timed(&database, short, AT + 1, Some(AT + 1));

        let finished = activity(&database, app).finished.map(|run| run.id);

        assert_eq!(finished, Some(long), "{LAST_FINISHED}");
    }

    #[test]
    fn a_run_left_started_before_a_finished_one_is_not_open() {
        let (_temp, database, app) = installed();
        let crashed = begin(&database, app);
        let later = begin(&database, app);
        database
            .finish_app_run(later, completed(Vec::new()), LIMIT)
            .unwrap();
        timed(&database, crashed, AT, None);
        timed(&database, later, AT + 1, Some(AT + 2));

        let glance = activity(&database, app);

        assert_eq!(glance.open, None, "{OVERTAKEN}");
        assert_eq!(
            glance.finished.map(|run| run.id),
            Some(later),
            "{OVERTAKEN}"
        );
    }

    #[test]
    fn installing_afresh_drops_what_an_earlier_installation_left() {
        let (_temp, database, app) = installed();
        run(&database, app, LIMIT, vec![put(KEY, VALUE, Expect::Any)]);
        begin(&database, app);
        database
            .set_app_bindings(app, &[binding(ROLE, &[GET])])
            .unwrap();
        database
            .pause_app_triggers(app, &[TRIGGER], PAUSED_DETAIL)
            .unwrap();
        database.raise_app_state_version(app, 2).unwrap();

        let fresh = database.reinstall_app(NAME, GENERAL).unwrap();

        let installation = database.app_installation(NAME).unwrap().unwrap();
        assert_ne!(fresh, app, "{FRESH_INSTALL}");
        assert_eq!(
            (installation.id, installation.state_version),
            (fresh, 0),
            "{FRESH_INSTALL}"
        );
        assert_eq!(
            database.app_state_get(fresh, KEY).unwrap(),
            None,
            "{FRESH_INSTALL}"
        );
        assert!(
            database.app_activity(None, 0).unwrap().is_empty(),
            "{FRESH_INSTALL}"
        );
    }

    /// Installs [`NAME`] in the first of two new spaces and shares it with the second.
    fn installed_in_a_space() -> (TempDir, SessionDatabase, AppId, [SpaceId; 2]) {
        let temp = TempDir::new().unwrap();
        let database = open(&temp);
        let spaces = [HOME, GUEST].map(|name| {
            let space = NewSpace {
                name: name.to_owned(),
                parent: ALL_SPACES,
                limits: Limits::default(),
                default_mode: None,
            };
            database.spaces().create(space, SPACE_ACTOR).unwrap().id
        });
        let app = database.reinstall_app(NAME, spaces[0]).unwrap();
        database
            .spaces()
            .share(
                ItemKind::App,
                NAME,
                spaces[1],
                Some(Access::Use),
                SPACE_ACTOR,
            )
            .unwrap();
        (temp, database, app, spaces)
    }

    fn accesses(database: &SessionDatabase, spaces: [SpaceId; 2]) -> [Option<Access>; 2] {
        let tree = database.spaces().tree().unwrap();
        spaces.map(|space| tree.access(space, ItemKind::App, NAME))
    }

    #[test]
    fn a_name_installed_in_another_space_is_taken() {
        let (_temp, database, app, spaces) = installed_in_a_space();

        let error = database.reinstall_app(NAME, spaces[1]).unwrap_err();

        assert!(
            matches!(&error, AppError::NameTaken(name) if name == NAME),
            "{error}"
        );
        let installation = database.app_installation(NAME).unwrap().unwrap();
        assert_eq!(installation.id, app);
        assert_eq!(
            accesses(&database, spaces),
            [Some(Access::Home), Some(Access::Use)]
        );

        assert_ne!(database.reinstall_app(NAME, spaces[0]).unwrap(), app);
        assert_eq!(accesses(&database, spaces), [Some(Access::Home), None]);
    }

    #[test]
    fn uninstalling_forgets_home_and_shares() {
        let (_temp, database, app, spaces) = installed_in_a_space();

        database.uninstall_app(app).unwrap();

        assert_eq!(accesses(&database, spaces), [None, None]);
        database.reinstall_app(NAME, spaces[1]).unwrap();
        assert_eq!(accesses(&database, spaces), [None, Some(Access::Home)]);
    }

    #[test]
    fn a_dismissed_run_fails_once_and_settles_its_occurrence() {
        let (_temp, database, app) = installed();
        database
            .record_app_occurrence(occurrence(app, OCCURRENCE_KEY, AT))
            .unwrap();
        let claimed = claim(&database, HOLDER, AT);
        let Started::Run(run) = database
            .begin_app_trigger_run(start(app), &trigger_start(claimed[0].id, HOLDER, AT, 1))
            .unwrap()
        else {
            panic!("{DISMISSED}");
        };

        database
            .dismiss_app_run(app, run, OUTCOME, DISMISSED_DETAIL)
            .unwrap();
        let again = database.dismiss_app_run(app, run, OUTCOME, DISMISSED_DETAIL);

        let record = database.app_run(app, run).unwrap().unwrap();
        assert_eq!(
            (record.status, record.outcome.as_deref()),
            (RunStatus::Failed, Some(OUTCOME)),
            "{DISMISSED}"
        );
        assert!(record.finished_at.is_some(), "{DISMISSED}");
        let settled = record_of(&database, app, OCCURRENCE_KEY);
        assert_eq!(
            (settled.status, settled.detail.as_deref()),
            (OccurrenceStatus::Failed, Some(DISMISSED_DETAIL)),
            "{DISMISSED}"
        );
        assert!(
            matches!(again, Err(AppError::AlreadyFinished { .. })),
            "{DISMISSED}"
        );
        assert!(
            claim(&database, HOLDER, AT + LEASE_MS).is_empty(),
            "{DISMISSED}"
        );
    }

    fn session_run(database: &SessionDatabase, app: AppId, session: &str, at: u64) {
        let run = database
            .begin_app_run(RunStart {
                principal: Principal::Session,
                principal_id: Some(session),
                ..start(app)
            })
            .unwrap();
        database
            .connection()
            .execute(
                "UPDATE app_runs SET started_at = ?2 WHERE id = ?1",
                params![run.as_bytes().as_slice(), to_i64(at, CLOCK_FIELD).unwrap()],
            )
            .unwrap();
    }

    fn source_use(database: &SessionDatabase, app: AppId, session: &str, kind: SourceUse, at: u64) {
        assert!(database.record_app_session_use(app, session, kind).unwrap());
        database
            .connection()
            .execute(
                "UPDATE app_session_uses SET used_at = ?2 WHERE session = ?1",
                params![session, to_i64(at, CLOCK_FIELD).unwrap()],
            )
            .unwrap();
    }

    fn user(session: &str, via: SessionUse, used_at: u64) -> SessionUser {
        SessionUser {
            session: session.to_owned(),
            used_at,
            via,
        }
    }

    #[test]
    fn session_users_merge_calls_with_checkouts_and_publishes_newest_first() {
        let (_temp, database, app) = installed();
        begin(&database, app);
        session_run(&database, app, SESSION, AT);
        source_use(&database, app, SESSION, SourceUse::Checkout, AT + 1);
        session_run(&database, app, SESSION, AT + 3);
        source_use(&database, app, OTHER_SESSION, SourceUse::Checkout, AT + 1);
        source_use(&database, app, OTHER_SESSION, SourceUse::Publish, AT + 2);
        source_use(&database, app, THIRD_SESSION, SourceUse::Checkout, AT + 4);

        let users = database.app_session_users(app, PAGE).unwrap();

        assert_eq!(
            users,
            [
                user(THIRD_SESSION, SessionUse::Checkout, AT + 4),
                user(SESSION, SessionUse::Run, AT + 3),
                user(OTHER_SESSION, SessionUse::Publish, AT + 2),
            ],
            "{SESSION_USERS_ORDER}"
        );
        assert_eq!(
            database.app_session_users(app, 1).unwrap(),
            [user(THIRD_SESSION, SessionUse::Checkout, AT + 4)]
        );
    }

    #[test_case(SourceUse::Publish, SessionUse::Publish ; "publish_wins_over_a_run")]
    #[test_case(SourceUse::Checkout, SessionUse::Checkout ; "checkout_wins_over_a_run")]
    fn session_users_name_a_source_use_over_a_run_at_the_same_time(
        kind: SourceUse,
        via: SessionUse,
    ) {
        let (_temp, database, app) = installed();
        begin(&database, app);
        session_run(&database, app, SESSION, AT);
        source_use(&database, app, SESSION, kind, AT);

        assert_eq!(
            database.app_session_users(app, PAGE).unwrap(),
            [user(SESSION, via, AT)],
            "{SESSION_USERS_TIE}"
        );
    }

    #[test]
    fn an_app_keeps_only_the_sessions_that_used_its_source_last() {
        let (_temp, database, app) = installed();
        let sessions: Vec<String> = (0..=MAX_SESSION_USES)
            .map(|index| format!("{SESSION}-{index:02}"))
            .collect();
        for (at, session) in (AT..).zip(&sessions) {
            source_use(&database, app, session, SourceUse::Checkout, at);
        }

        let kept: Vec<String> = database
            .app_session_users(app, PAGE * PAGE)
            .unwrap()
            .into_iter()
            .map(|user| user.session)
            .collect();

        assert_eq!(kept.len(), sessions.len() - 1, "{SESSION_USES_CAPPED}");
        assert!(!kept.contains(&sessions[0]), "{SESSION_USES_CAPPED}");
    }

    #[test]
    fn uninstalling_forgets_the_sessions_that_used_the_source() {
        let (_temp, database, app) = installed();
        source_use(&database, app, SESSION, SourceUse::Publish, AT);

        database.uninstall_app(app).unwrap();

        assert!(
            !database
                .record_app_session_use(app, SESSION, SourceUse::Checkout)
                .unwrap()
        );
        assert!(
            database.app_session_users(app, PAGE).unwrap().is_empty(),
            "{CASCADE}"
        );
    }
}
