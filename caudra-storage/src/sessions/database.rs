//! Canonical SQLite storage for structured session state.
//!
//! One global database owns one current row for each retained logical value.
//! History suffixes are immutable inserts, but replacements overwrite canonical
//! rows transactionally; there is deliberately no event or projection table.
//! Generic message, usage, and rich-output values stay opaque Serde JSON so this
//! crate does not acquire dependencies on provider or agent types.
//!
//! New canonical values serialize and enforce compiled payload/scalar limits
//! before `BEGIN IMMEDIATE`, then use `write_version` to reject stale
//! same-session snapshots. A cursor advances only after commit. Global growth is
//! not capped: diagnostics and warnings must not delete canonical sessions or
//! reject otherwise valid writes.
//!
//! Managed full tool outputs, rewind archives, and the change records a session
//! holds remain external. Deletes enqueue their idempotent cleanup in the same
//! transaction as the structured delete because SQLite cannot atomically remove
//! those files.

use std::array;
use std::cell::Cell;
#[cfg(test)]
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, c_int};
use std::fs::{self, File, Metadata, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::num::NonZeroUsize;
use std::ops::ControlFlow;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{MAIN_SEPARATOR, Path, PathBuf, absolute};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::thread::{self, available_parallelism};
use std::time::{Duration, Instant};

use crate::auth::now_millis;
use crate::cache_warming::WarmingSummary;
use crate::computer_history::{self, Binding, HistoryError, Retention};
use crate::permission_state::{
    PermissionHistoryScan, RawPermissionSession, RawPermissionSnapshot,
    validate_conversation_record, validate_review_only_change,
};
use crate::speed_samples::TABLES as SPEED_SAMPLES_TABLES;
use rusqlite::backup::{Backup, Progress as BackupProgress};
use rusqlite::ffi::{self, Error as SqliteErrorCode};
use rusqlite::limits::Limit;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{
    Connection, Error as SqliteError, ErrorCode, MAIN_DB, OpenFlags, OptionalExtension, Row,
    Transaction, TransactionBehavior, named_params, params, params_from_iter,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tracing::{field, warn};
use zstd::stream::read::Decoder;

pub use projections::{BackfillStep, ProjectionBackfill, StreamFacts};
use projections::{add_facts, decode_stream_facts, query_stream_facts, write_stream_facts};

/// The run tables schema 5 created and schema 60 drops.
macro_rules! workflow_tables {
    () => {
        r#"
CREATE TABLE workflow_runs (
    run_id           TEXT PRIMARY KEY,
    session_id       BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    display_name     TEXT NOT NULL,
    workflow_name    TEXT NOT NULL,
    source_kind      TEXT NOT NULL CHECK(source_kind IN ('builtin', 'project', 'user')),
    source_path      TEXT,
    source_digest    TEXT NOT NULL,
    language_version INTEGER NOT NULL,
    abi_version      INTEGER NOT NULL,
    source           TEXT NOT NULL,
    args             TEXT NOT NULL CHECK(json_valid(args)),
    objective        TEXT,
    launch_mode      TEXT NOT NULL,
    status           TEXT NOT NULL CHECK(status IN ('active', 'paused', 'budget_limited', 'interrupted', 'completed', 'cancelled', 'failed')),
    pause_kind       TEXT,
    pause_message    TEXT,
    revision         INTEGER NOT NULL DEFAULT 0,
    execution_epoch  INTEGER NOT NULL DEFAULT 0,
    phase            TEXT,
    agent_budget     INTEGER NOT NULL,
    agents_admitted  INTEGER NOT NULL DEFAULT 0,
    usage            TEXT NOT NULL CHECK(json_valid(usage)),
    roster           TEXT NOT NULL CHECK(json_valid(roster)),
    result           TEXT CHECK(result IS NULL OR json_valid(result)),
    error            TEXT,
    outbox_pending   INTEGER NOT NULL DEFAULT 0 CHECK(outbox_pending IN (0, 1)),
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL,
    bytes            INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(run_id AS BLOB)) + length(CAST(display_name AS BLOB))
        + length(CAST(workflow_name AS BLOB)) + coalesce(length(CAST(source_path AS BLOB)), 0)
        + length(CAST(source_digest AS BLOB)) + length(CAST(source AS BLOB))
        + length(CAST(args AS BLOB)) + coalesce(length(CAST(objective AS BLOB)), 0)
        + length(CAST(launch_mode AS BLOB)) + coalesce(length(CAST(pause_kind AS BLOB)), 0)
        + coalesce(length(CAST(pause_message AS BLOB)), 0) + coalesce(length(CAST(phase AS BLOB)), 0)
        + length(CAST(usage AS BLOB)) + length(CAST(roster AS BLOB))
        + coalesce(length(CAST(result AS BLOB)), 0) + coalesce(length(CAST(error AS BLOB)), 0)
    ) STORED
) STRICT;

CREATE INDEX workflow_runs_by_session ON workflow_runs(session_id, created_at);

CREATE TABLE workflow_calls (
    run_id       TEXT NOT NULL REFERENCES workflow_runs(run_id) ON DELETE CASCADE,
    call_key     INTEGER NOT NULL,
    kind         TEXT NOT NULL CHECK(kind IN ('agent', 'parallel', 'scratch_file', 'decision')),
    request_hash TEXT NOT NULL,
    request      TEXT NOT NULL CHECK(json_valid(request)),
    state        TEXT NOT NULL CHECK(state IN ('started', 'completed', 'failed')),
    result       TEXT CHECK(result IS NULL OR json_valid(result)),
    error        TEXT,
    task_id      TEXT,
    started_at   INTEGER NOT NULL,
    finished_at  INTEGER,
    tokens_used  INTEGER NOT NULL DEFAULT 0,
    duration_ms  INTEGER NOT NULL DEFAULT 0,
    bytes        INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(run_id AS BLOB)) + length(CAST(request_hash AS BLOB))
        + length(CAST(request AS BLOB)) + coalesce(length(CAST(result AS BLOB)), 0)
        + coalesce(length(CAST(error AS BLOB)), 0) + coalesce(length(CAST(task_id AS BLOB)), 0)
    ) STORED,
    PRIMARY KEY(run_id, call_key)
) STRICT;
"#
    };
}

/// The receipts table schema 13 created and schema 60 drops.
macro_rules! workflow_receipts_table {
    () => {
        "
CREATE TABLE workflow_receipts (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    PRIMARY KEY(session_id, run_id, revision)
) WITHOUT ROWID;
"
    };
}

/// The run timeline schema 6 created and schema 60 drops.
macro_rules! workflow_events_table {
    () => {
        r#"
CREATE TABLE workflow_run_events (
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id) ON DELETE CASCADE,
    seq    INTEGER NOT NULL,
    at     INTEGER NOT NULL,
    kind   TEXT NOT NULL CHECK(kind IN ('phase', 'log')),
    text   TEXT NOT NULL,
    bytes  INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(run_id AS BLOB)) + length(CAST(text AS BLOB))
    ) STORED,
    PRIMARY KEY(run_id, seq)
) STRICT;
"#
    };
}

/// Undoes schema 71. The automation rows it dropped stay dropped.
#[cfg(test)]
macro_rules! hooks_downgrade {
    () => {
        concat!(
            "DROP TABLE hook_actions; DROP TABLE hook_firings; DROP TABLE hook_sources; \
             DROP TABLE hook_bindings;\n\
             DELETE FROM script_reports WHERE run_id IN \
                 (SELECT run_id FROM script_runs WHERE surface = 'hook');\n\
             DELETE FROM script_calls WHERE run_id IN \
                 (SELECT run_id FROM script_runs WHERE surface = 'hook');\n\
             DELETE FROM script_runs WHERE surface = 'hook';\n",
            crate::script_runs::rebuild_surfaces!(v70, "v71"),
            crate::automation::tables!(current, current, current),
            crate::automation::firing_delivery_column!()
        )
    };
}

/// Undoes schema 99.
#[cfg(test)]
macro_rules! spaces_downgrade {
    () => {
        "ALTER TABLE agent_sessions DROP COLUMN name; ALTER TABLE agent_sessions DROP COLUMN limits; \
         ALTER TABLE agent_revisions DROP COLUMN limits; ALTER TABLE deliveries DROP COLUMN space_id; \
         ALTER TABLE messages DROP COLUMN space_id; DROP INDEX sessions_by_space; ALTER TABLE sessions DROP COLUMN space_id; \
         DROP TABLE session_uses; DROP TABLE space_spend; DROP TABLE space_revisions; \
         DROP TABLE space_items; DROP TABLE spaces;\n"
    };
}

/// Undoes schema 98 and later.
#[cfg(test)]
macro_rules! computer_history_downgrade {
    () => {
        concat!(
            spaces_downgrade!(),
            "DROP TRIGGER computer_history_saved; DROP TABLE computer_history; DROP TABLE computer_archives;\n"
        )
    };
}

/// Undoes schema 97 and later.
#[cfg(test)]
macro_rules! node_restart_downgrade {
    () => {
        concat!(
            computer_history_downgrade!(),
            "ALTER TABLE computer_nodes DROP COLUMN restart_verified;\n\
             ALTER TABLE computer_nodes DROP COLUMN restart_revision;\n"
        )
    };
}

/// Undoes schema 96 and later.
#[cfg(test)]
macro_rules! computer_nodes_downgrade {
    () => {
        concat!(
            node_restart_downgrade!(),
            "DROP TRIGGER computer_node_removed; DROP TRIGGER computer_node_discarded;\n\
         DROP TABLE computer_nodes;\n"
        )
    };
}

/// Undoes schema 95 and later.
#[cfg(test)]
macro_rules! boot_purpose_downgrade {
    () => {
        concat!(
            computer_nodes_downgrade!(),
            "ALTER TABLE computer_lifecycles DROP COLUMN mirror_policy;\n\
             ALTER TABLE computer_lifecycles DROP COLUMN boot_purpose;\n"
        )
    };
}

/// Undoes schema 94 and later.
#[cfg(test)]
macro_rules! inference_downgrade {
    () => {
        concat!(
            boot_purpose_downgrade!(),
            "DROP TABLE inference_attempts;\n"
        )
    };
}

/// Undoes schema 93 and later.
#[cfg(test)]
macro_rules! template_mirrors_downgrade {
    () => {
        concat!(
            inference_downgrade!(),
            "DROP TABLE computer_template_mirrors; \
             ALTER TABLE computer_templates DROP COLUMN source; \
             ALTER TABLE computer_templates DROP COLUMN manager; \
             ALTER TABLE computer_template_systems DROP COLUMN kept_for_pinned;\n"
        )
    };
}

/// Undoes schema 92.
#[cfg(test)]
macro_rules! hub_firewall_profiles_downgrade {
    () => {
        "DROP INDEX computer_firewall_profiles_hub;\n\
         ALTER TABLE computer_firewall_profiles DROP COLUMN digest;\n\
         ALTER TABLE computer_firewall_profiles DROP COLUMN hub_profile_id;\n\
         ALTER TABLE computer_firewall_profiles DROP COLUMN tenure;\n\
         ALTER TABLE computer_firewall_profiles DROP COLUMN hub;\n\
         ALTER TABLE computer_firewall_profiles DROP COLUMN source;\n"
    };
}

/// Undoes schema 91.
#[cfg(test)]
macro_rules! computer_lifecycles_downgrade {
    () => {
        "DROP TABLE computer_lifecycles; DROP TABLE computer_template_systems; \
         DROP TABLE computer_templates; DROP TABLE computer_firewall_profiles;\n"
    };
}

/// Undoes schema 90.
#[cfg(test)]
macro_rules! computers_downgrade {
    () => {
        "DROP TABLE computers;\n"
    };
}

/// Undoes schema 89, dropping the derived facts it added.
#[cfg(test)]
macro_rules! session_projections_downgrade {
    () => {
        "ALTER TABLE subagent_streams DROP COLUMN projection;\n"
    };
}

/// Undoes schema 88.
#[cfg(test)]
macro_rules! agent_holder_downgrade {
    () => {
        "ALTER TABLE agents DROP COLUMN holder_session;\n"
    };
}

/// Undoes schema 87, filing each endpoint's spend under its bare name again
/// and adding it to spend already filed there.
#[cfg(test)]
macro_rules! endpoint_usage_downgrade {
    () => {
        "INSERT INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, purpose, \
                 ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, \
                 cost, priced_turns, unpriced_turns, project, worktree) \
             SELECT bucket_start, substr(provider, instr(provider, ':') + 1), provider_account, \
                 model, cwd, purpose, ephemeral, subscription, input_tokens, output_tokens, \
                 cache_creation, cache_read, cost, priced_turns, unpriced_turns, project, worktree \
             FROM usage_ledger WHERE instr(provider, ':') > 0 \
             ON CONFLICT(bucket_start, provider, provider_account, model, cwd, purpose, ephemeral, \
                 subscription) DO UPDATE SET \
                 input_tokens = input_tokens + excluded.input_tokens, \
                 output_tokens = output_tokens + excluded.output_tokens, \
                 cache_creation = cache_creation + excluded.cache_creation, \
                 cache_read = cache_read + excluded.cache_read, \
                 cost = cost + excluded.cost, \
                 priced_turns = priced_turns + excluded.priced_turns, \
                 unpriced_turns = unpriced_turns + excluded.unpriced_turns;\n\
         DELETE FROM usage_ledger WHERE instr(provider, ':') > 0;\n\
         INSERT INTO model_usage (session_id, model, input_tokens, output_tokens, cache_creation, \
                 cache_read, cost, subscription_cost, no_cost_estimate) \
             SELECT session_id, substr(model, instr(model, ':') + 1), input_tokens, output_tokens, \
                 cache_creation, cache_read, cost, subscription_cost, no_cost_estimate \
             FROM model_usage WHERE model LIKE 'decisions:%' OR model LIKE 'embeddings:%' \
                 OR model LIKE 'images:%' \
             ON CONFLICT(session_id, model) DO UPDATE SET \
                 input_tokens = input_tokens + excluded.input_tokens, \
                 output_tokens = output_tokens + excluded.output_tokens, \
                 cache_creation = cache_creation + excluded.cache_creation, \
                 cache_read = cache_read + excluded.cache_read, \
                 cost = coalesce(cost + excluded.cost, cost, excluded.cost), \
                 subscription_cost = coalesce(subscription_cost + excluded.subscription_cost, \
                     subscription_cost, excluded.subscription_cost), \
                 no_cost_estimate = max(no_cost_estimate, excluded.no_cost_estimate);\n\
         DELETE FROM model_usage WHERE model LIKE 'decisions:%' OR model LIKE 'embeddings:%' \
             OR model LIKE 'images:%';\n"
    };
}

/// Undoes schema 86.
#[cfg(test)]
macro_rules! reasoning_estimated_downgrade {
    () => {
        "ALTER TABLE efficiency_turn_models DROP COLUMN reasoning_estimated;\n\
         ALTER TABLE efficiency_tasks DROP COLUMN reasoning_estimated;\n"
    };
}

/// Undoes schema 85.
#[cfg(test)]
macro_rules! provider_account_tables_downgrade {
    () => {
        "ALTER TABLE provider_account_health RENAME TO credential_health;\n\
         ALTER TABLE credential_health RENAME COLUMN provider_account TO credential;\n\
         ALTER TABLE provider_account_switches RENAME TO credential_switches;\n\
         ALTER TABLE credential_switches RENAME COLUMN from_provider_account TO from_credential;\n\
         ALTER TABLE credential_switches RENAME COLUMN to_provider_account TO to_credential;\n\
         ALTER TABLE usage_ledger RENAME COLUMN provider_account TO credential;\n\
         ALTER TABLE cache_warm_episodes RENAME COLUMN provider_account TO credential;\n"
    };
}

/// Undoes schema 84.
#[cfg(test)]
macro_rules! message_control_downgrade {
    () => {
        "DROP INDEX deliveries_node; ALTER TABLE deliveries DROP COLUMN recipient_node;\n\
         DROP TABLE owner_message_reads; DROP TABLE message_topics;\n\
         DROP INDEX messages_sender; DROP INDEX messages_node;\n\
         DROP INDEX deliveries_recipient; DROP INDEX deliveries_status;\n\
         DROP INDEX group_work_state; DROP INDEX work_attempts_owner;\n"
    };
}

/// Undoes schema 82, stripping the prefix from every messaging name it gave one.
#[cfg(test)]
macro_rules! peer_names_downgrade {
    () => {
        "UPDATE agent_aliases SET alias = substr(alias, 6) WHERE alias LIKE 'peer!_%' ESCAPE '!';\n\
         UPDATE messages SET sender_handle = substr(sender_handle, 6) \
             WHERE sender_handle LIKE 'peer!_%' ESCAPE '!';\n\
         UPDATE deliveries SET recipient_handle = substr(recipient_handle, 6) \
             WHERE recipient_handle LIKE 'peer!_%' ESCAPE '!';\n\
         UPDATE group_work SET owner_handle = substr(owner_handle, 6) \
             WHERE owner_handle LIKE 'peer!_%' ESCAPE '!';\n\
         UPDATE work_attempts SET owner_handle = substr(owner_handle, 6) \
             WHERE owner_handle LIKE 'peer!_%' ESCAPE '!';\n\
         UPDATE app_bindings SET role = '@' || substr(role, 7) \
             WHERE service = 'session' AND role LIKE '@peer!_%' ESCAPE '!';\n\
         UPDATE sessions SET metadata = json_set(metadata, '$.peer_controls.handle', \
             substr(metadata ->> '$.peer_controls.handle', 6)) \
             WHERE metadata ->> '$.peer_controls.handle' LIKE 'peer!_%' ESCAPE '!';\n\
         UPDATE mail_tokens SET scopes = json_set(scopes, '$.aliases', json((\
             SELECT json_group_array(CASE \
                 WHEN value LIKE '@peer!_%' ESCAPE '!' THEN '@' || substr(value, 7) \
                 WHEN value LIKE 'peer!_%' ESCAPE '!' THEN substr(value, 6) ELSE value END) \
             FROM json_each(scopes, '$.aliases')))) \
             WHERE json_type(scopes, '$.aliases') = 'array';\n\
         UPDATE mail_subscriptions SET filter = json_set(filter, '$.agents', json((\
             SELECT json_group_array(CASE \
                 WHEN value LIKE '@peer!_%' ESCAPE '!' THEN '@' || substr(value, 7) \
                 WHEN value LIKE 'peer!_%' ESCAPE '!' THEN substr(value, 6) ELSE value END) \
             FROM json_each(filter, '$.agents')))) \
             WHERE json_type(filter, '$.agents') = 'array';\n"
    };
}

/// Undoes schemas 84 and 83.
#[cfg(test)]
macro_rules! efficiency_downgrade {
    () => {
        concat!(
            message_control_downgrade!(),
            "DROP TABLE efficiency_labels; DROP TABLE efficiency_turn_models; \
             DROP TABLE efficiency_turns; DROP TABLE efficiency_tasks;\n"
        )
    };
}

/// Undoes schema 81.
#[cfg(test)]
macro_rules! memory_used_here_downgrade {
    () => {
        "ALTER TABLE memory_collections DROP COLUMN used_here;\n"
    };
}

/// Undoes schema 80.
#[cfg(test)]
macro_rules! speed_responses_downgrade {
    () => {
        "ALTER TABLE speed_samples DROP COLUMN responses; \
         ALTER TABLE speed_samples DROP COLUMN visible_bytes;\n"
    };
}

/// Undoes schemas 92 to 79, including the collection generation triggers.
#[cfg(test)]
macro_rules! collection_generations_downgrade {
    () => {
        concat!(
            template_mirrors_downgrade!(),
            hub_firewall_profiles_downgrade!(),
            computer_lifecycles_downgrade!(),
            computers_downgrade!(),
            session_projections_downgrade!(),
            agent_holder_downgrade!(),
            endpoint_usage_downgrade!(),
            reasoning_estimated_downgrade!(),
            provider_account_tables_downgrade!(),
            efficiency_downgrade!(),
            peer_names_downgrade!(),
            memory_used_here_downgrade!(),
            speed_responses_downgrade!(),
            "DROP TRIGGER memory_collection_born; DROP TRIGGER memory_collection_gone; \
             DROP TABLE memory_collection_generations;\n"
        )
    };
}

#[cfg(test)]
pub(crate) const COLLECTION_GENERATIONS_DOWNGRADE: &str = collection_generations_downgrade!();

/// Undoes schemas 86 to 78 in a migration fixture.
#[cfg(test)]
macro_rules! memory_placement_downgrade {
    () => {
        concat!(
            collection_generations_downgrade!(),
            "DROP TABLE memory_placement_moves; DROP TABLE memory_placement_guards; \
             DROP TABLE memory_placement_items; DROP TABLE memory_placement_jobs; \
             DROP TABLE memory_placement_original;\n"
        )
    };
}

/// Undoes schemas 86 to 77.
#[cfg(test)]
macro_rules! memory_collections_downgrade {
    () => {
        concat!(memory_placement_downgrade!(), "DROP TABLE memory_sync_history; DROP TABLE memory_sync_former; DROP TABLE memory_sync_detached; \
         ALTER TABLE memory_sync_accepted DROP COLUMN epoch; \
         DROP TABLE memory_sync_creates; DROP TABLE memory_transfers; \
         DROP TABLE memory_collections;\n\
         CREATE TABLE memory_sync_offers (\n    \
             hub        TEXT NOT NULL,\n    \
             collection TEXT NOT NULL,\n    \
             PRIMARY KEY(hub, collection)\n\
         ) STRICT, WITHOUT ROWID;\n")
    };
}

/// Undoes schema 76.
#[cfg(test)]
macro_rules! speed_samples_downgrade {
    () => {
        "DROP TABLE speed_resets; DROP TABLE speed_samples; DROP TABLE speed_endpoints;\n"
    };
}

/// Undoes schema 75.
#[cfg(test)]
macro_rules! project_registry_downgrade {
    () => {
        "DROP TABLE project_node_bindings; DROP TABLE project_bindings; \
         DROP INDEX project_evidence_by_value; DROP TABLE project_evidence; \
         DROP TABLE project_aliases; DROP TABLE projects;\n"
    };
}

/// Undoes schema 74.
#[cfg(test)]
macro_rules! app_session_uses_downgrade {
    () => {
        "DROP INDEX app_runs_sessions; DROP TABLE app_session_uses;\n"
    };
}

/// Undoes schema 72.
#[cfg(test)]
macro_rules! app_activity_downgrade {
    () => {
        "DROP TRIGGER app_runs_begun; DROP TRIGGER app_runs_ended; \
         DROP TRIGGER app_occurrences_recorded; DROP TRIGGER app_occurrences_moved; \
         DROP TRIGGER app_bindings_granted; DROP TRIGGER app_bindings_regranted; \
         DROP INDEX app_runs_open; DROP INDEX app_runs_finished; DROP TABLE app_trigger_pauses; \
         ALTER TABLE app_installations DROP COLUMN activity_clock;\n"
    };
}

/// Undoes schema 70.
#[cfg(test)]
macro_rules! apps_downgrade {
    () => {
        "DROP TABLE app_commissions; DROP TABLE app_occurrences; DROP TABLE app_ui_approvals; \
         DROP TABLE app_bindings; \
         DROP TABLE app_runs; \
         DROP TABLE app_state; \
         DROP TABLE app_installations;"
    };
}

/// Undoes schemas 77, 76, 75, 74, 72, 71 and 70, for tests outside this module.
#[cfg(test)]
pub(crate) const APPS_DOWNGRADE: &str = concat!(
    memory_collections_downgrade!(),
    speed_samples_downgrade!(),
    project_registry_downgrade!(),
    app_session_uses_downgrade!(),
    app_activity_downgrade!(),
    hooks_downgrade!(),
    apps_downgrade!()
);
/// Undoes schema 69.
#[cfg(test)]
macro_rules! usage_place_downgrade {
    () => {
        "ALTER TABLE usage_ledger DROP COLUMN project;\n\
         ALTER TABLE usage_ledger DROP COLUMN worktree;\n\
         ALTER TABLE tool_ledger DROP COLUMN project;\n\
         ALTER TABLE tool_ledger DROP COLUMN worktree;\n\
         ALTER TABLE cache_warm_episodes DROP COLUMN project;\n\
         ALTER TABLE cache_warm_episodes DROP COLUMN worktree;\n"
    };
}

#[cfg(test)]
pub(crate) const USAGE_PLACE_DOWNGRADE: &str = usage_place_downgrade!();

/// Undoes schema 68.
#[cfg(test)]
macro_rules! remote_content_downgrade {
    () => {
        "DROP TABLE remote_content_trust;\n"
    };
}

/// Undoes schema 67.
#[cfg(test)]
macro_rules! credential_tables_downgrade {
    () => {
        "ALTER TABLE credential_health RENAME TO account_health;\n\
         ALTER TABLE account_health RENAME COLUMN credential TO account;\n\
         ALTER TABLE credential_switches RENAME TO account_switches;\n\
         ALTER TABLE account_switches RENAME COLUMN from_credential TO from_account;\n\
         ALTER TABLE account_switches RENAME COLUMN to_credential TO to_account;\n\
         ALTER TABLE usage_ledger RENAME COLUMN credential TO account;\n\
         ALTER TABLE cache_warm_episodes RENAME COLUMN credential TO account;\n"
    };
}

/// Undoes schema 66's columns. The sessions it deleted stay deleted.
#[cfg(test)]
macro_rules! local_sessions_downgrade {
    () => {
        "DROP INDEX sessions_listing;\n\
         ALTER TABLE sessions ADD COLUMN workspace_source TEXT NOT NULL DEFAULT '';\n\
         ALTER TABLE sessions ADD COLUMN workspace_authority TEXT NOT NULL DEFAULT '';\n\
         ALTER TABLE sessions ADD COLUMN workspace_principal TEXT NOT NULL DEFAULT '';\n\
         ALTER TABLE sessions ADD COLUMN workspace_project TEXT NOT NULL DEFAULT '';\n\
         ALTER TABLE sessions ADD COLUMN workspace_cursor TEXT NOT NULL DEFAULT '';\n\
         ALTER TABLE sessions ADD COLUMN workspace_cursor_label TEXT;\n\
         CREATE INDEX sessions_workspace_updated ON sessions(\n    \
         workspace_source, workspace_authority, workspace_principal,\n    \
         workspace_project, workspace_cursor, updated_at DESC, id DESC\n);\n\
         CREATE INDEX sessions_listing ON sessions(\n    \
         workspace_source, updated_at DESC, id DESC, cwd, title, model, pin_order,\n    \
         archived_at, write_version\n);\n"
    };
}

/// Undoes schema 65.
#[cfg(test)]
macro_rules! call_state_downgrade {
    () => {
        concat!(
            "DROP INDEX script_calls_by_seq;\n\
             ALTER TABLE script_calls RENAME TO script_calls_v65;\n",
            crate::script_runs::tables!(current),
            "INSERT INTO script_calls (run_id, call_id, name, request, replay_safe, seq, ok, \
             result, at_us)\n\
             SELECT run_id, call_id, name, request, replay_safe, seq, ok, result, at_us \
             FROM script_calls_v65;\nDROP TABLE script_calls_v65;\n\
             DROP TABLE commission_keys;\nALTER TABLE commissions DROP COLUMN answer;\n"
        )
    };
}

/// Undoes schema 64.
#[cfg(test)]
macro_rules! mail_requests_downgrade {
    () => {
        concat!(
            "DROP INDEX messages_thread; ALTER TABLE messages DROP COLUMN sender_principal; \
             ALTER TABLE messages DROP COLUMN skipped; \
             ALTER TABLE messages DROP COLUMN parent_seq; \
             ALTER TABLE messages DROP COLUMN root_seq; DROP TABLE mail_requests;",
            crate::mail_ingress::idempotency_table_v58!()
        )
    };
}

/// Undoes schema 63.
#[cfg(test)]
macro_rules! browser_profiles_downgrade {
    () => {
        "DROP TABLE browser_project_profiles; DROP TABLE browser_profiles;"
    };
}

/// Undoes schema 62.
#[cfg(test)]
macro_rules! memory_downgrade {
    () => {
        concat!(
            "DROP TABLE memory_sync_members; DROP TABLE memory_sync_heads; \
             DROP TABLE memory_sync_notes; DROP TABLE memory_sync_applied; \
             DROP TABLE memory_sync_accepted; DROP TABLE memory_sync_offers; \
             DROP TABLE memory_sync_mirror; DROP TABLE memory_sync_outbox; \
             DROP TABLE memory_sync_deleted; DROP TABLE memory_sync_forgotten; \
             DROP TABLE memory_sync_floors; \
             ALTER TABLE memory_nodes DROP COLUMN through_seq; \
             DROP TABLE memory_index; \
             DROP TABLE memory_dream_scopes; DROP TABLE memory_reads; DROP TABLE memory_stable; \
             DROP TABLE memory_dreamed; \
             DROP TABLE memory_dream_days; DROP TABLE memory_claims; DROP TABLE memory_cues; \
             DROP TABLE memory_pending; \
             ALTER TABLE learning_edits DROP COLUMN op; \
             ALTER TABLE learning_edits DROP COLUMN proposal;\n\
             DROP TABLE memory_access;\nDROP INDEX memory_entries_name;\n\
             ALTER TABLE memory_entries RENAME TO memory_entries_v62;\n",
            crate::memory_journal::entries_table_v23!(),
            "INSERT INTO memory_entries \
             (scope, seq, kind, name, heading, hash, origin, created_ms, forgotten, body) \
             SELECT scope, seq, kind, name, heading, hash, origin, created_ms, forgotten, body \
             FROM memory_entries_v62;\nDROP TABLE memory_entries_v62;\n\
             ALTER TABLE learning_runs DROP COLUMN kind; ALTER TABLE learning_runs DROP COLUMN counts; \
             ALTER TABLE learning_runs DROP COLUMN contradicted;"
        )
    };
}

/// Undoes schema 61.
#[cfg(test)]
macro_rules! turn_invocations_downgrade {
    () => {
        "ALTER TABLE turn_totals DROP COLUMN invocation_id;"
    };
}

/// Undoes schema 60.
#[cfg(test)]
macro_rules! workflows_downgrade {
    () => {
        concat!(
            crate::automation::rebuild_firings!(
                v59,
                v59,
                "automation_firings_v60",
                "automation_actions_v60"
            ),
            crate::script_runs::rebuild_runs!(v59, "v60"),
            workflow_tables!(),
            workflow_events_table!(),
            workflow_receipts_table!()
        )
    };
}
/// Undoes schemas 77 to 60.
#[cfg(test)]
pub(crate) const WORKFLOWS_DOWNGRADE: &str = concat!(
    memory_collections_downgrade!(),
    speed_samples_downgrade!(),
    project_registry_downgrade!(),
    app_session_uses_downgrade!(),
    app_activity_downgrade!(),
    hooks_downgrade!(),
    apps_downgrade!(),
    usage_place_downgrade!(),
    remote_content_downgrade!(),
    credential_tables_downgrade!(),
    local_sessions_downgrade!(),
    call_state_downgrade!(),
    mail_requests_downgrade!(),
    browser_profiles_downgrade!(),
    memory_downgrade!(),
    turn_invocations_downgrade!(),
    workflows_downgrade!()
);

/// Undoes schema 59.
#[cfg(test)]
macro_rules! worktree_origins_downgrade {
    () => {
        "DROP TABLE worktree_origins;"
    };
}

/// Undoes schema 58.
#[cfg(test)]
macro_rules! messaging_downgrade {
    () => {
        concat!(
            crate::automation::rebuild_firings!(v57, v59, "automation_firings_v58", "automation_actions_v58"),
        "DROP TABLE commission_spans; DROP TABLE mail_subscriptions; DROP TABLE mail_events; \
         DROP TABLE commission_notes; DROP TABLE commissions; \
         DROP TABLE spend_reports; DROP TABLE token_spend; DROP TABLE agent_spend; \
         DROP TABLE chains; DROP TABLE mail_links; \
         DELETE FROM work_groups WHERE internal = 1; \
         ALTER TABLE work_groups DROP COLUMN internal; \
         ALTER TABLE group_work DROP COLUMN hop; ALTER TABLE group_work DROP COLUMN chain_id; \
         DROP TABLE agent_sessions; DROP TABLE spend_owed; DROP TABLE mail_owed; \
         DROP TABLE mail_held; \
         DROP TABLE mail_journal; DROP TABLE mail_outcomes; DROP TABLE mail_queue; \
         DROP TABLE agent_conversations; DROP TABLE agent_revisions; \
         DROP TABLE agent_aliases; DROP TABLE agents; \
         DROP TABLE mail_idempotency; DROP TABLE mail_token_usage; DROP TABLE mail_tokens; \
         ALTER TABLE messages DROP COLUMN sender_hold; \
         ALTER TABLE messages DROP COLUMN sender_node_label; \
         ALTER TABLE messages DROP COLUMN sender_token; ALTER TABLE messages DROP COLUMN sender_node;"
        )
    };
}

/// Undoes schema 57.
#[cfg(test)]
macro_rules! sessions_listing_downgrade {
    () => {
        "DROP INDEX sessions_listing;"
    };
}

/// Schema 56 changes data, not the table layout.
#[cfg(test)]
macro_rules! prefixed_ids_downgrade {
    () => {
        "DELETE FROM state WHERE scope = 'global' AND key = 'migration.prefixed_ids.pending';"
    };
}

/// Undoes schema 55.
#[cfg(test)]
macro_rules! board_downgrade {
    () => {
        "DROP TABLE board_card_refs; DROP TABLE board_card_sessions; DROP TABLE board_cards; \
         DROP TABLE board_lanes; DROP TABLE board_clocks;"
    };
}

/// Undoes schema 54.
#[cfg(test)]
macro_rules! commit_origins_downgrade {
    () => {
        "DROP TABLE commit_origins;"
    };
}

/// Undoes schema 53.
#[cfg(test)]
macro_rules! tool_call_record_downgrade {
    () => {
        "ALTER TABLE tool_outputs DROP COLUMN record; DROP TABLE turn_totals;"
    };
}

/// Undoes schemas 71 to 52, for the tests here and in the modules below that
/// start from an older schema.
#[cfg(test)]
macro_rules! session_arrangement_downgrade {
    () => {
        concat!(
            memory_collections_downgrade!(),
            speed_samples_downgrade!(),
            project_registry_downgrade!(),
            app_session_uses_downgrade!(),
            app_activity_downgrade!(),
            hooks_downgrade!(),
            apps_downgrade!(),
            usage_place_downgrade!(),
            remote_content_downgrade!(),
            credential_tables_downgrade!(),
            local_sessions_downgrade!(),
            call_state_downgrade!(),
            mail_requests_downgrade!(),
            browser_profiles_downgrade!(),
            memory_downgrade!(),
            turn_invocations_downgrade!(),
            workflows_downgrade!(),
            worktree_origins_downgrade!(),
            messaging_downgrade!(),
            sessions_listing_downgrade!(),
            prefixed_ids_downgrade!(),
            board_downgrade!(),
            commit_origins_downgrade!(),
            tool_call_record_downgrade!(),
            "ALTER TABLE sessions DROP COLUMN archived_at; ALTER TABLE sessions DROP COLUMN pin_order;"
        )
    };
}

#[path = "checkpointer.rs"]
mod checkpointer;
#[path = "fresh_database.rs"]
mod fresh_database;
#[path = "local_sessions.rs"]
mod local_sessions;
#[path = "media_payloads.rs"]
mod media_payloads;
#[path = "node_ids.rs"]
mod node_ids;
#[path = "peer_names.rs"]
mod peer_names;
#[path = "prefixed_ids.rs"]
mod prefixed_ids;
#[path = "projections.rs"]
mod projections;
#[path = "runtime_pool.rs"]
mod runtime_pool;
#[path = "source_code_rename.rs"]
mod source_code_rename;

pub use checkpointer::{CheckpointStall, take_checkpoint_stall};
pub use runtime_pool::RuntimeDatabase;
pub use source_code_rename::SOURCE_CODE_TOOL_RENAMES;

use super::change_stores::{ChangeStores, registered_change_stores, release_everywhere};
use super::lease::{SessionLease, held_server, held_sessions};
use super::progress::{CHECKPOINT_PHASE, MIGRATION, MigrationEvent, PRUNE, PruneEvent};
use super::{
    Deferred, ItemUse, ListingKey, Pin, ProjectUsageRelocation, ProjectedRows, RewriteStamps,
    SESSION_VERSION, Session, SessionArrangement, SessionError, SessionListing, SessionLocation,
    SessionMeta, SessionRelocation, SessionRelocationResult, SessionRows, SessionSummary,
    StoredSubagent, StoredSubagentOutcome, StoredSubagentTaskSpec, StoredTokenUsage,
    StoredToolUsage, UsedBySession, next_epoch,
};
use crate::background::{JobOwner, accept_owned_job_event, copy_background_tasks};
use crate::backups::{database_migration_backup, permission_review_backup};
use crate::board::bump_linked_board_clocks;
use crate::endpoint_usage::ledger_endpoints;
use crate::history_search::{MERGE_ONCE, RESUME_MERGING, STOP_MERGING};
use crate::hooks::{
    SESSION_HOOK_BYTES, accept_hook_delivery, hook_delivery_of, hook_running, hook_totals,
    relocate_hooks, trim_hooks,
};
use crate::id::{Id, IdKind, ItemId, MessageId, SessionId, SpaceId};
use crate::mail_journal::{self, JournalEntry, JournalWrite};
use crate::media::MediaStore;
use crate::retention::SessionFacts;
use crate::script_runs::{SESSION_SCRIPT_BYTES, trim_script_runs};
use crate::spaces::{self, session_space};
use crate::state::{
    WorkspaceTabs, remove_relocated_workspace_tabs, write_relocated_workspace_tabs,
};
use crate::tool_calls::ToolCallRecord;
use crate::tool_ledger::{Latency, ToolOutcome};
use crate::tool_outputs::{copy_saved_outputs, delete_session_outputs};
use crate::turn_totals::TurnTotals;
use crate::usage_ledger::{
    LedgerPurpose, SessionAmounts, SessionIdentity, SessionRow, SessionSlice, SessionUsage,
    UsageFilters, UsageQuery,
};
use crate::usage_merge::current_model_usage;
use crate::usage_place::{self, Place};
use crate::workspace_binding::StoredWorkspaceBinding;
use crate::{
    StateClass, StateDir, StorageError, downgrade_lock, existing_state_lock,
    lock_session_artifacts, lock_session_artifacts_within, paths, shared_existing_state_lock,
    shared_state_lock, sync_parent_dir_durable, try_exclusive_existing_state_lock,
    try_upgrade_lock,
};

pub const SESSIONS_DB_FILE: &str = "caudra.db";
pub const SESSIONS_DB_LOCK_FILE: &str = "caudra.db.lock";
/// What separates a nested call's id from the id of the call it ran in, and
/// the character after it, which bounds the nested ids of one call.
const NESTED_CALL_SEPARATOR: &str = ":";
const NESTED_CALL_END: &str = ";";
/// Two branches, so each searches the key's range: an `OR` of the two
/// matches made SQLite scan every output of the session once per call.
const CALL_OUTPUTS_QUERY: &str = "SELECT tool_id, payload, record FROM tool_outputs \
     WHERE session_id = ?1 AND tool_id = ?2 \
     UNION ALL SELECT tool_id, payload, record FROM tool_outputs \
     WHERE session_id = ?1 AND tool_id > ?2 || ?3 AND tool_id < ?2 || ?4";

macro_rules! usage_params {
    ($filters:expr, $providers:expr $(, $key:literal : $value:expr)*) => {
        named_params! {
            ":providers": $providers.provider,
            ":account_providers": $providers.account,
            ":project": $filters.project,
            ":worktree": $filters.worktree,
            ":purpose": $filters.purpose,
            ":provider_account_provider": $filters.provider_account.as_ref().map(|(provider, _)| provider),
            ":provider_account": $filters.provider_account.as_ref().map(|(_, name)| name),
            ":model_provider": $filters.model.as_ref().map(|(provider, _)| provider),
            ":model": $filters.model.as_ref().map(|(_, model)| model),
            $($key: $value,)*
        }
    };
}

const USAGE_FILTERS: &str =
    "(:providers IS NULL OR provider IN (SELECT value FROM json_each(:providers)))
    AND (:project IS NULL OR project = :project)
    AND (:worktree IS NULL OR worktree = :worktree) AND (:purpose IS NULL OR purpose = :purpose)
    AND (:provider_account IS NULL OR (provider_account = :provider_account
        AND (provider = :provider_account_provider
            OR provider IN (SELECT value FROM json_each(:account_providers)))))
    AND (:model IS NULL OR (provider = :model_provider AND model = :model))";
/// The provider keys the provider filter and the account filter take in,
/// each a JSON array, `None` for the filter's own provider alone.
#[derive(Debug, Default)]
pub(crate) struct ProviderKeys {
    pub(crate) provider: Option<String>,
    pub(crate) account: Option<String>,
}

const BUCKET_COLUMNS: &str = "bucket_start, provider, provider_account, model, cwd, purpose, ephemeral,
    subscription, input_tokens, output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns,
    project, worktree";

const SCHEMA_VERSION: i64 = 99;
const PROVIDER_ACCOUNTS_VERSION: i64 = 85;
const REASONING_ESTIMATED_VERSION: i64 = 86;
const ENDPOINT_USAGE_VERSION: i64 = 87;
const AGENT_HOLDER_VERSION: i64 = 88;
const SESSION_PROJECTIONS_VERSION: i64 = 89;
const COMPUTERS_VERSION: i64 = 90;
const COMPUTER_LIFECYCLES_VERSION: i64 = 91;
const HUB_FIREWALL_PROFILES_VERSION: i64 = 92;
const TEMPLATE_MIRRORS_VERSION: i64 = 93;
const INFERENCE_VERSION: i64 = 94;
const BOOT_PURPOSE_VERSION: i64 = 95;
const COMPUTER_NODES_VERSION: i64 = 96;
const NODE_RESTART_VERSION: i64 = 97;
const COMPUTER_HISTORY_VERSION: i64 = 98;
const SPACES_VERSION: i64 = 99;
const APPLICATION_ID: i64 = i32::from_be_bytes(*b"CAUD") as i64;
/// Pages copied per step of the pre-migration backup. The whole file is copied
/// under the initialization lock, so this only bounds how long the backup holds
/// SQLite's read lock between steps.
const BACKUP_PAGES_PER_STEP: c_int = 1024;
const INCREMENTAL_AUTO_VACUUM: i64 = 2;
const PAGE_SIZE: i64 = 4096;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// A write that waited for, or held, the lock this long is logged with its
/// pid, so a shared log names who kept other processes' saves waiting.
pub const SLOW_WRITE_THRESHOLD: Duration = Duration::from_secs(1);
const SAVE_FULL_OPERATION: &str = "session full save";
const SAVE_DELTA_OPERATION: &str = "session delta save";
const SAVE_TARGETED_OPERATION: &str = "session targeted save";
const DELETED_BYTES_FIELD: &str = "deleted byte_count";
const RECREATE_OPERATION: &str = "session recreate";
const RUNTIME_CONTENTION_BUDGET: Duration = Duration::from_secs(30);
const RUNTIME_INITIAL_BACKOFF: Duration = Duration::from_millis(10);
const RUNTIME_MAX_BACKOFF: Duration = Duration::from_millis(100);
const SESSION_OPEN_CONNECTION: &str = "opening session database";
const SESSION_OPEN_READ: &str = "loading session transcript";
const SESSION_OPEN_MARK: &str = "recording session open";
const SESSION_OPEN_PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
const RUNTIME_CONNECTION_SETUP: &str = "connection setup";
const USAGE_SAVEPOINT: &str = "SAVEPOINT usage_riders";
const USAGE_SAVEPOINT_ROLLBACK: &str = "ROLLBACK TO usage_riders";
const USAGE_SAVEPOINT_RELEASE: &str = "RELEASE usage_riders";
const RUNTIME_OWNER_CHECKPOINT: &str = "job owner checkpoint";
const INITIALIZATION_LOCKED: &str = "session database initialization is locked";
/// What `journal_size_limit` keeps. The WAL is a ring buffer that a checkpoint
/// resets rather than shrinks, and this limit only truncates it back down to
/// itself, so this is a floor for the observed `-wal` size after any burst, not
/// a cap on an active WAL. A size alarm therefore has to sit above it.
pub const WAL_RETENTION_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 8 * 1024 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 256;
pub const MAX_TITLE_BYTES: usize = 1024;
const TITLE_FIELD: &str = "session title";
const MAX_OWNER_CHECKPOINTS: usize = 128;
const MAX_OWNER_CHECKPOINT_MESSAGES: usize = 16_384;
const MAX_OWNER_CHECKPOINT_SESSION_BYTES: usize = 64 * 1024 * 1024;
const OWNER_CHECKPOINT_FIELD: &str = "job owner checkpoint";
const EMPTY_OWNER_CHECKPOINT_ID: &str = "owner invocation and task identifiers must not be empty";
const MAX_PATH_BYTES: usize = 32 * 1024;
const MAX_JSON_DEPTH: usize = 64;
const MAX_IMAGES_PER_ITEM: usize = 16;
const MAX_DECODED_IMAGE_BYTES: usize = 24 * 1024 * 1024;
pub(crate) const MAX_SQLITE_VALUE_BYTES: i32 = 40 * 1024 * 1024;
/// Ceiling on the `logical_bytes` of a session hydrated in full. That figure is the sum
/// of uncompressed payload lengths, so it is a proxy for hydration work rather
/// than for resident bytes: the rows reach memory compressed and land as typed
/// structures. Configurable because the right ceiling is a property of the
/// machine, which this crate cannot see.
const DEFAULT_MAX_EAGER_LOAD_BYTES: usize = 1024 * 1024 * 1024;
/// Level 3 won the codec gate in `benches/payload_codecs.rs`: its ratio ties
/// gzip-6 to within a few percent on every size band, while decompressing 2.4x
/// to 3.2x faster, and decompression is what a session load waits on. Level 9
/// buys under 0.4x more ratio for a 30x slower compress.
const PAYLOAD_COMPRESSION_LEVEL: i32 = 3;
const PAYLOAD_DECOMPRESSION_FAILED: &str = "payload could not be decompressed";
/// The longest text [`compress_payload`] stores, a background task's transcript being the longest
/// any writer keeps, so decoding a damaged or planted row stops here rather than filling memory.
pub(crate) const MAX_DECOMPRESSED_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
/// A window as long as the longest payload: no frame [`compress_payload`] writes needs more, and
/// the decoder would otherwise accept one of 128 MiB.
const MAX_PAYLOAD_WINDOW_LOG: u32 = MAX_DECOMPRESSED_PAYLOAD_BYTES.ilog2();
const PAYLOAD_FIELD: &str = "payload";
/// Rows between progress reports during a payload rewrite.
const PAYLOAD_PROGRESS_INTERVAL: u64 = 512;
/// Pages between progress reports while a freelist is being reclaimed.
const RECLAIM_PROGRESS_INTERVAL: u64 = 1024;
const COMMIT_PHASE: &str = "committing";
const WAL_JOURNAL_MODE: &str = "wal";
/// What `wal_checkpoint` reports for both frame counts when it could not read
/// the WAL, as when another connection holds the checkpoint lock.
const UNKNOWN_WAL_FRAMES: i64 = -1;
/// Rows one decode worker must have before a second one is worth starting.
const PARALLEL_DECODE_MIN_ROWS: usize = 256;
const HISTORY_KIND: &str = "history item";
const SUBAGENT_HISTORY_KIND: &str = "subagent history item";
const TOOL_OUTPUT_KIND: &str = "tool output";
const DECODE_WORKER_PANICKED: &str = "a payload decode worker panicked";
const OWNER_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const OTHER_USER_PERMISSIONS: u32 = 0o077;
const WAL_SUFFIX: &str = "-wal";
const SHM_SUFFIX: &str = "-shm";
const DATABASE_SIDECAR_SUFFIXES: [&str; 3] = [WAL_SUFFIX, SHM_SUFFIX, "-journal"];
/// The private root of the local change stores, one per workspace key.
pub const WORKSPACE_CHANGES_DIR: &str = "workspace-changes";
const CLEANUP_RETRY_DELAY_MS: i64 = 60_000;
const PENDING_ARCHIVE_ORPHAN_GRACE: Duration = Duration::from_secs(60 * 60);
/// Frees what a deleted or trimmed session holds in the local change stores.
const CHANGE_RECORDS_CLEANUP: &str = "change_records";
/// Queued before change records. Prune removes the snapshot directories these
/// named whole, so a pending one is dropped.
const LEGACY_SNAPSHOT_CLEANUP: &str = "snapshot";
const ARTIFACT_CLEANUP_KINDS: [&str; 2] = ["archive", CHANGE_RECORDS_CLEANUP];
const SESSION_AUTOMATIONS_CLEANUP: &str = "session_automations";
const SESSION_SECRETS_CLEANUP: &str = "session_secrets";
/// Kinds that belong to the session itself, so trimming it keeps them.
const DELETION_ONLY_CLEANUP_KINDS: [&str; 2] =
    [SESSION_AUTOMATIONS_CLEANUP, SESSION_SECRETS_CLEANUP];
const DELETION_CLEANUP_KINDS: [&str; 4] = [
    "archive",
    CHANGE_RECORDS_CLEANUP,
    SESSION_AUTOMATIONS_CLEANUP,
    SESSION_SECRETS_CLEANUP,
];
const NO_CHANGE_STORES: &str =
    "this process cannot reach the change stores; a Caudra session or storage command will";
/// What a session's file revert relies on, which the transcript tier drops.
const RECORD_COVERAGE_FIELD: &str = "record_coverage";
const RECORD_COVERAGE_STORE_PATH: &str = "$.record_coverage.store";
const STATE_SCOPE_GLOBAL: &str = "global";
const PERMISSION_RULES_KEY: &str = "permission.rules";
const PERMISSION_METADATA_KEY: &str = "structured_permission_rules";
const PERMISSION_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
const PERMISSION_SNAPSHOT_SESSIONS: usize = 10_000;
const INVALID_PERMISSION_REPAIR: &str =
    "invalid or stale permission review repair; refresh the preview";
const NO_NAMED_HOLDERS: &str =
    "another Caudra process, a storage command, or a reader has it open; close it and start again";
const NAMED_HOLDERS: &str = "close these open sessions and start again:";
const STOP_SERVER: &str = "stop the Caudra server";
const START_AGAIN: &str = "and start again";
const UNKNOWN_SESSION_TITLE: &str = "<untitled>";
const UNKNOWN_PROJECT: &str = "-";
const HOME_TILDE: &str = "~";
const PID_HEADER: &str = "PID";
const SESSION_HEADER: &str = "SESSION";
const PROJECT_HEADER: &str = "PROJECT";
const TITLE_HEADER: &str = "TITLE";
const UNKNOWN_PID: &str = "-";
const COLUMN_GAP: &str = "  ";
const TABLE_INDENT: &str = "  ";
const MAX_HOLDER_TITLE_BYTES: usize = 60;
const TITLE_ELLIPSIS: &str = "...";
/// Bounds the id parser: a prefixed item id is 30 bytes, a legacy one at most 22.
const MAX_HISTORY_ID_BYTES: usize = 30;
/// Rich tool output rows at or below this size survive a trim so old
/// transcripts keep their todo panels and other small structured records.
const TRIM_KEEP_OUTPUT_BYTES: i64 = 4096;
const SESSION_OPEN_ELSEWHERE: &str = "session is open in another Caudra instance";
const UNKNOWN_CLEANUP_KIND: &str = "unknown cleanup job kind";
const READ_ONLY_DATABASE_UNAVAILABLE: &str = "read-only inspection requires both WAL and SHM sidecars or exclusive access to an offline database without sidecars; retry after other connections close";
const WAL_PERSISTENCE_CONFIGURATION_FAILED: &str = "failed to configure SQLite WAL persistence";
const URI_HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
#[cfg(not(unix))]
const INVALID_SQLITE_URI_PATH: &str = "SQLite URI paths must be valid UTF-8 on this platform";
const RELOCATION_PENDING_REVERT: &str = "the source workspace has a pending revert or restore";
const RELOCATION_HOOK: &str = "stop running hook firings before relocating";
/// The character after [`MAIN_SEPARATOR`], so every path below a directory
/// sorts before `<directory>` followed by this.
pub(crate) const AFTER_SEPARATOR: char = (MAIN_SEPARATOR as u8 + 1) as char;
/// Session metadata about the plan, whose file is kept in the project state a
/// relocation may leave behind.
const RELOCATION_PLAN_FIELDS: [&str; 3] = ["plan_path", "plan_target", "plan_written"];
/// Session metadata about the directory a relocation leaves behind.
const RELOCATION_WORKSPACE_FIELDS: [&str; 3] = [
    "structured_permission_rules",
    "permission_mode",
    RECORD_COVERAGE_FIELD,
];

static EAGER_LOAD_LIMIT: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_EAGER_LOAD_BYTES);

/// Applies the configured ceiling. A process global rather than a field because
/// `caudra-config` depends on this crate, so the value can only arrive from
/// above, and every `SessionDatabase::open` would otherwise have to carry it.
pub fn set_eager_load_limit(bytes: usize) {
    EAGER_LOAD_LIMIT.store(bytes, Ordering::Relaxed);
}

pub fn eager_load_limit() -> usize {
    EAGER_LOAD_LIMIT.load(Ordering::Relaxed)
}

/// Lifetime spend, aggregated into hourly buckets. Deliberately carries no
/// `session_id` and no foreign key: forgetting a session must not erase what it
/// cost. Growth is bounded by time, model, and project rather than by session
/// count, and nothing reads it to decide whether a session is correct, so losing
/// it costs reporting and nothing else.
///
/// `cost` is the priced sum rather than a nullable per-entry price: a bucket
/// mixes priced and unpriced turns, so `SUM(cost)` alone would quietly
/// understate. `unpriced_turns` is what makes the shortfall countable.
///
/// `purpose` separates the conversation from what Caudra spends on its own, so
/// a bill can name goal evaluation, compaction, or titles. The model cannot
/// stand in for it: those workloads often run on the chat model.
///
/// `subscription` says whether anyone was invoiced. A subscription bucket holds
/// the API list price for its tokens, which is a real number about a bill that
/// never arrives, so summing the two together would overstate spend.
///
/// `credential`, which schema 85 renames to `provider_account`, names which of
/// the provider's accounts answered, so spend can be split per account. Empty
/// means unknown: every row recorded before accounts existed, and any turn that
/// reached no named account.
const USAGE_LEDGER_TABLE: &str = r#"
CREATE TABLE usage_ledger (
    bucket_start   INTEGER NOT NULL,
    provider       TEXT NOT NULL,
    credential     TEXT NOT NULL DEFAULT '',
    model          TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    purpose        TEXT NOT NULL,
    ephemeral      INTEGER NOT NULL CHECK(ephemeral IN (0, 1)),
    subscription   INTEGER NOT NULL CHECK(subscription IN (0, 1)),
    input_tokens   INTEGER NOT NULL,
    output_tokens  INTEGER NOT NULL,
    cache_creation INTEGER NOT NULL,
    cache_read     INTEGER NOT NULL,
    cost           REAL NOT NULL,
    priced_turns   INTEGER NOT NULL,
    unpriced_turns INTEGER NOT NULL,
    PRIMARY KEY(bucket_start, provider, credential, model, cwd, purpose, ephemeral, subscription)
) STRICT, WITHOUT ROWID;
"#;

/// What the `1 -> 2` step actually produced. Frozen: replaying history must
/// rebuild the shape of the day, not today's shape, or `2 -> 3` would find its
/// work already done and the chain would stop describing what happened.
const USAGE_LEDGER_TABLE_V2: &str = r#"
CREATE TABLE usage_ledger (
    bucket_start   INTEGER NOT NULL,
    provider       TEXT NOT NULL,
    model          TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    ephemeral      INTEGER NOT NULL CHECK(ephemeral IN (0, 1)),
    input_tokens   INTEGER NOT NULL,
    output_tokens  INTEGER NOT NULL,
    cache_creation INTEGER NOT NULL,
    cache_read     INTEGER NOT NULL,
    cost           REAL NOT NULL,
    priced_turns   INTEGER NOT NULL,
    unpriced_turns INTEGER NOT NULL,
    PRIMARY KEY(bucket_start, provider, model, cwd, ephemeral)
) STRICT, WITHOUT ROWID;
"#;

/// A `WITHOUT ROWID` primary key cannot be widened in place, so the table is
/// rebuilt. Everything recorded before the split was the conversation or was
/// billed as if it were, and `chat` is the honest name for that.
const USAGE_LEDGER_ADD_PURPOSE: &str = r#"
ALTER TABLE usage_ledger RENAME TO usage_ledger_v2;
CREATE TABLE usage_ledger (
    bucket_start   INTEGER NOT NULL,
    provider       TEXT NOT NULL,
    model          TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    purpose        TEXT NOT NULL,
    ephemeral      INTEGER NOT NULL CHECK(ephemeral IN (0, 1)),
    input_tokens   INTEGER NOT NULL,
    output_tokens  INTEGER NOT NULL,
    cache_creation INTEGER NOT NULL,
    cache_read     INTEGER NOT NULL,
    cost           REAL NOT NULL,
    priced_turns   INTEGER NOT NULL,
    unpriced_turns INTEGER NOT NULL,
    PRIMARY KEY(bucket_start, provider, model, cwd, purpose, ephemeral)
) STRICT, WITHOUT ROWID;
INSERT INTO usage_ledger
    SELECT bucket_start, provider, model, cwd, 'chat', ephemeral, input_tokens,
           output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns
    FROM usage_ledger_v2;
DROP TABLE usage_ledger_v2;
"#;

/// Rebuilt again for the same reason `2 -> 3` rebuilt it: the payer joins the
/// primary key. Rows recorded before the split cannot say which payer they had,
/// and calling them billed leaves every existing all-time total exactly where it
/// was. `model_usage` only gains a column, so it is altered in place.
const USAGE_LEDGER_ADD_SUBSCRIPTION: &str = r#"
ALTER TABLE usage_ledger RENAME TO usage_ledger_v3;
CREATE TABLE usage_ledger (
    bucket_start   INTEGER NOT NULL,
    provider       TEXT NOT NULL,
    model          TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    purpose        TEXT NOT NULL,
    ephemeral      INTEGER NOT NULL CHECK(ephemeral IN (0, 1)),
    subscription   INTEGER NOT NULL CHECK(subscription IN (0, 1)),
    input_tokens   INTEGER NOT NULL,
    output_tokens  INTEGER NOT NULL,
    cache_creation INTEGER NOT NULL,
    cache_read     INTEGER NOT NULL,
    cost           REAL NOT NULL,
    priced_turns   INTEGER NOT NULL,
    unpriced_turns INTEGER NOT NULL,
    PRIMARY KEY(bucket_start, provider, model, cwd, purpose, ephemeral, subscription)
) STRICT, WITHOUT ROWID;
INSERT INTO usage_ledger
    SELECT bucket_start, provider, model, cwd, purpose, ephemeral, 0, input_tokens,
           output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns
    FROM usage_ledger_v3;
DROP TABLE usage_ledger_v3;
ALTER TABLE model_usage ADD COLUMN subscription_cost REAL;
"#;

/// Rebuilt a third time, now for the provider account. No row recorded before
/// accounts can say which one answered, so every existing row keeps the empty account
/// and every existing total stays where it was. The columns are named rather
/// than taken by position because the new one sits inside the old order.
const USAGE_LEDGER_ADD_ACCOUNT: &str = r#"
ALTER TABLE usage_ledger RENAME TO usage_ledger_v4;
CREATE TABLE usage_ledger (
    bucket_start   INTEGER NOT NULL,
    provider       TEXT NOT NULL,
    account        TEXT NOT NULL DEFAULT '',
    model          TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    purpose        TEXT NOT NULL,
    ephemeral      INTEGER NOT NULL CHECK(ephemeral IN (0, 1)),
    subscription   INTEGER NOT NULL CHECK(subscription IN (0, 1)),
    input_tokens   INTEGER NOT NULL,
    output_tokens  INTEGER NOT NULL,
    cache_creation INTEGER NOT NULL,
    cache_read     INTEGER NOT NULL,
    cost           REAL NOT NULL,
    priced_turns   INTEGER NOT NULL,
    unpriced_turns INTEGER NOT NULL,
    PRIMARY KEY(bucket_start, provider, account, model, cwd, purpose, ephemeral, subscription)
) STRICT, WITHOUT ROWID;
INSERT INTO usage_ledger (bucket_start, provider, model, cwd, purpose, ephemeral, subscription,
                          input_tokens, output_tokens, cache_creation, cache_read, cost,
                          priced_turns, unpriced_turns)
    SELECT bucket_start, provider, model, cwd, purpose, ephemeral, subscription, input_tokens,
           output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns
    FROM usage_ledger_v4;
DROP TABLE usage_ledger_v4;
"#;

/// What tools did, in the same two shapes spend is kept in: a per-session
/// breakdown that dies with its transcript, and an hourly ledger that outlives
/// it. A forgotten session must not take the project's tool history with it,
/// for the same reason it must not take what it cost.
///
/// `outcome` joins both primary keys rather than sitting beside a plain error
/// counter. It holds `ok` or one of the agent's low-cardinality failure
/// classes, so the grain is bounded at seven rows per key and an error rate can
/// say why it is what it is. Errors are `calls` summed where `outcome` is not
/// `ok`.
///
/// `duration_ms` is a sum, and `latency` a log-scale histogram of the same
/// durations. A sum survives being merged across buckets and a percentile does
/// not, so the distribution is stored rather than the answer taken from it.
///
/// `tokens` is the estimated size of the model-facing result, which is what a
/// tool actually costs the context window.
const TOOL_USAGE_TABLES: &str = r#"
CREATE TABLE session_tool_usage (
    session_id      BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    tool            TEXT NOT NULL,
    source          TEXT NOT NULL,
    outcome         TEXT NOT NULL,
    calls           INTEGER NOT NULL,
    duration_ms     INTEGER NOT NULL,
    tokens          INTEGER NOT NULL,
    latency         BLOB NOT NULL,
    PRIMARY KEY(session_id, tool, source, outcome)
) STRICT, WITHOUT ROWID;

CREATE TABLE tool_ledger (
    bucket_start    INTEGER NOT NULL,
    tool            TEXT NOT NULL,
    source          TEXT NOT NULL,
    cwd             TEXT NOT NULL,
    outcome         TEXT NOT NULL,
    calls           INTEGER NOT NULL,
    duration_ms     INTEGER NOT NULL,
    tokens          INTEGER NOT NULL,
    latency         BLOB NOT NULL,
    PRIMARY KEY(bucket_start, tool, source, cwd, outcome)
) STRICT, WITHOUT ROWID;
"#;

/// A session's spend by why the model was called, beside `model_usage`'s by
/// which model answered. It dies with its session, like `model_usage`; the
/// usage ledger keeps the lifetime figure.
const SESSION_PURPOSE_USAGE_TABLE: &str = r#"
CREATE TABLE session_purpose_usage (
    session_id        BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    purpose           TEXT NOT NULL,
    input_tokens      INTEGER NOT NULL,
    output_tokens     INTEGER NOT NULL,
    cache_creation    INTEGER NOT NULL,
    cache_read        INTEGER NOT NULL,
    cost              REAL,
    subscription_cost REAL,
    PRIMARY KEY(session_id, purpose)
) STRICT, WITHOUT ROWID;
"#;

/// Where the user placed each session among the others. Columns of their
/// own because no save of a session writes them, so a process that holds a
/// session open never undoes a pin or an archive another one made. Sessions
/// pinned before the order existed keep their pins, newest first.
const SESSION_ARRANGEMENT_COLUMNS: &str = r#"
ALTER TABLE sessions ADD COLUMN pin_order INTEGER;
ALTER TABLE sessions ADD COLUMN archived_at INTEGER;
UPDATE sessions SET pin_order = (
    SELECT count(*) FROM sessions AS newer
    WHERE newer.pinned = 1 AND (newer.updated_at > sessions.updated_at
        OR (newer.updated_at = sessions.updated_at AND newer.id > sessions.id))
) WHERE pinned = 1;
"#;

const USAGE_NO_COST_ESTIMATE_COLUMNS: &str = r#"
ALTER TABLE model_usage ADD COLUMN no_cost_estimate INTEGER NOT NULL DEFAULT 0 CHECK(no_cost_estimate IN (0, 1));
ALTER TABLE session_purpose_usage ADD COLUMN no_cost_estimate INTEGER NOT NULL DEFAULT 0 CHECK(no_cost_estimate IN (0, 1));
"#;

/// Schema 69: each ledger row names its project and worktree beside its cwd
/// (see [`crate::usage_place`]). Both are functions of `cwd`, so no primary
/// key changes. Rows from before are placed by [`crate::usage_place::backfill`].
const USAGE_PLACE_COLUMNS: &str = r#"
ALTER TABLE usage_ledger ADD COLUMN project TEXT NOT NULL DEFAULT '';
ALTER TABLE usage_ledger ADD COLUMN worktree TEXT NOT NULL DEFAULT '';
ALTER TABLE tool_ledger ADD COLUMN project TEXT NOT NULL DEFAULT '';
ALTER TABLE tool_ledger ADD COLUMN worktree TEXT NOT NULL DEFAULT '';
ALTER TABLE cache_warm_episodes ADD COLUMN project TEXT NOT NULL DEFAULT '';
ALTER TABLE cache_warm_episodes ADD COLUMN worktree TEXT NOT NULL DEFAULT '';
"#;

/// A per-session usage table, keyed by the column that names its rows, with
/// the field names a corrupt counter is reported under.
struct UsageTable {
    name: &'static str,
    key: &'static str,
    fields: [&'static str; 4],
}

const MODEL_USAGE: UsageTable = UsageTable {
    name: "model_usage",
    key: "model",
    fields: [
        "model_usage.input_tokens",
        "model_usage.output_tokens",
        "model_usage.cache_creation",
        "model_usage.cache_read",
    ],
};

const PURPOSE_USAGE: UsageTable = UsageTable {
    name: "session_purpose_usage",
    key: "purpose",
    fields: [
        "session_purpose_usage.input_tokens",
        "session_purpose_usage.output_tokens",
        "session_purpose_usage.cache_creation",
        "session_purpose_usage.cache_read",
    ],
};

/// Shared so the reader and the project move cannot drift into different column
/// orders behind the same row mapper.
const TOOL_BUCKET_COLUMNS: &str =
    "bucket_start, tool, source, cwd, outcome, calls, duration_ms, tokens, latency";
const TURN_TOTALS_COLUMNS: &str = "input_tokens, output_tokens, cache_creation_input_tokens, \
     cache_read_input_tokens, cost_usd, model, provider, duration_ms";
const TOOL_LEDGER_LATENCY: &str = "tool_ledger.latency";
const SESSION_TOOL_LATENCY: &str = "session_tool_usage.latency";

/// Durable workflow runs and the journal of host calls each one made. Runs
/// belong to a session and go with it; calls belong to a run. `bytes` is
/// generated so the accounting can never drift from the row it describes.
const WORKFLOW_TABLES: &str = workflow_tables!();

const WORKFLOW_CALLS_ADD_DECISION: &str = r#"
ALTER TABLE workflow_calls RENAME TO workflow_calls_v14;

CREATE TABLE workflow_calls (
    run_id       TEXT NOT NULL REFERENCES workflow_runs(run_id) ON DELETE CASCADE,
    call_key     INTEGER NOT NULL,
    kind         TEXT NOT NULL CHECK(kind IN ('agent', 'parallel', 'scratch_file', 'decision')),
    request_hash TEXT NOT NULL,
    request      TEXT NOT NULL CHECK(json_valid(request)),
    state        TEXT NOT NULL CHECK(state IN ('started', 'completed', 'failed')),
    result       TEXT CHECK(result IS NULL OR json_valid(result)),
    error        TEXT,
    task_id      TEXT,
    started_at   INTEGER NOT NULL,
    finished_at  INTEGER,
    tokens_used  INTEGER NOT NULL DEFAULT 0,
    duration_ms  INTEGER NOT NULL DEFAULT 0,
    bytes        INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(run_id AS BLOB)) + length(CAST(request_hash AS BLOB))
        + length(CAST(request AS BLOB)) + coalesce(length(CAST(result AS BLOB)), 0)
        + coalesce(length(CAST(error AS BLOB)), 0) + coalesce(length(CAST(task_id AS BLOB)), 0)
    ) STORED,
    PRIMARY KEY(run_id, call_key)
) STRICT;

INSERT INTO workflow_calls (
    run_id, call_key, kind, request_hash, request, state, result, error,
    task_id, started_at, finished_at, tokens_used, duration_ms
)
SELECT run_id, call_key, kind, request_hash, request, state, result, error,
    task_id, started_at, finished_at, tokens_used, duration_ms
FROM workflow_calls_v14;

DROP TABLE workflow_calls_v14;
"#;

const WORKFLOW_RECEIPTS_TABLE: &str = workflow_receipts_table!();

/// The timeline of a run: every phase it entered and every line it logged,
/// in the order they happened. Viewing data only; replay never reads it.
const WORKFLOW_EVENTS_TABLE: &str = workflow_events_table!();

/// Payload columns become compressed blobs. The three tables are `WITHOUT
/// ROWID`, so each is rebuilt rather than altered, and the rows are copied by
/// [`compress_existing_payloads`] rather than by SQL: SQLite cannot compress,
/// and a SQL copy would write the uncompressed bytes a second time before the
/// rewrite replaced them.
///
/// `byte_count` keeps meaning the uncompressed length, so its two CHECK
/// constraints go with the column type. `json_valid` goes for the same reason;
/// [`SessionDatabase::validate_payload_json`] already enforces it on write.
///
/// Rebuilding leaves every original page on the freelist, so the file grows
/// before it shrinks: a 1.9 GB database measured 2.7 GB immediately after this
/// step and 781 MB once the pages came back. Reclaiming them takes far longer
/// than the rewrite itself, so it is left to `sweep::prune`, which already
/// vacuums the whole freelist on the background sweep rather than at startup.
const PAYLOAD_COMPRESSION_SCHEMA: &str = r#"
ALTER TABLE main_history_items RENAME TO main_history_items_v9;
ALTER TABLE tool_outputs RENAME TO tool_outputs_v9;
ALTER TABLE subagent_history_items RENAME TO subagent_history_items_v9;

CREATE TABLE main_history_items (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ordinal    INTEGER NOT NULL,
    payload    BLOB NOT NULL,
    byte_count INTEGER NOT NULL,
    PRIMARY KEY(session_id, ordinal)
) STRICT, WITHOUT ROWID;

CREATE TABLE tool_outputs (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    tool_id    TEXT NOT NULL,
    payload    BLOB NOT NULL,
    byte_count INTEGER NOT NULL,
    PRIMARY KEY(session_id, tool_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE subagent_history_items (
    session_id  BLOB NOT NULL,
    subagent_id TEXT NOT NULL,
    ordinal     INTEGER NOT NULL,
    payload     BLOB NOT NULL,
    byte_count  INTEGER NOT NULL,
    PRIMARY KEY(session_id, subagent_id, ordinal),
    FOREIGN KEY(session_id, subagent_id)
        REFERENCES subagent_streams(session_id, subagent_id)
        ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
"#;

/// The renamed tables [`PAYLOAD_COMPRESSION_SCHEMA`] leaves behind, paired with
/// the key columns that accompany each payload through the rewrite.
const COMPRESSED_PAYLOAD_TABLES: [PayloadRewrite; 3] = [
    PayloadRewrite {
        table: "main_history_items",
        legacy: "main_history_items_v9",
        keys: "session_id, ordinal",
        placeholders: "?1, ?2",
    },
    PayloadRewrite {
        table: "tool_outputs",
        legacy: "tool_outputs_v9",
        keys: "session_id, tool_id",
        placeholders: "?1, ?2",
    },
    PayloadRewrite {
        table: "subagent_history_items",
        legacy: "subagent_history_items_v9",
        keys: "session_id, subagent_id, ordinal",
        placeholders: "?1, ?2, ?3",
    },
];

/// One table's move from [`PAYLOAD_COMPRESSION_SCHEMA`]'s renamed original into
/// its compressed replacement.
struct PayloadRewrite {
    table: &'static str,
    legacy: &'static str,
    keys: &'static str,
    placeholders: &'static str,
}

/// One step of the schema chain. A fresh database gets [`SCHEMA`] at
/// [`SCHEMA_VERSION`] directly; only an existing database replays these.
struct Migration {
    from: i64,
    to: i64,
    sql: &'static str,
}

/// A macro so the tests that rebuild a schema between 16 and 35 can splice it
/// into their downgrade SQL with `concat!`.
macro_rules! shell_durations_tables {
    () => {
        r#"
CREATE TABLE shell_durations (
    workspace TEXT NOT NULL,
    family TEXT NOT NULL,
    digest BLOB NOT NULL CHECK(length(digest) = 32),
    ok INTEGER NOT NULL CHECK(ok BETWEEN 0 AND 4294967295),
    timeout INTEGER NOT NULL CHECK(timeout BETWEEN 0 AND 4294967295),
    cancelled INTEGER NOT NULL CHECK(cancelled BETWEEN 0 AND 4294967295),
    latency BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY(workspace, family, digest)
) STRICT, WITHOUT ROWID;
CREATE INDEX shell_durations_updated ON shell_durations(updated_at);
"#
    };
}

/// Per-command duration sketches from schema 16, retired at 36 by `shell_runs`.
const SHELL_DURATIONS_TABLES: &str = shell_durations_tables!();

const MIGRATIONS: &[Migration] = &[
    Migration {
        from: 1,
        to: 2,
        sql: USAGE_LEDGER_TABLE_V2,
    },
    Migration {
        from: 2,
        to: 3,
        sql: USAGE_LEDGER_ADD_PURPOSE,
    },
    Migration {
        from: 3,
        to: 4,
        sql: USAGE_LEDGER_ADD_SUBSCRIPTION,
    },
    Migration {
        from: 4,
        to: 5,
        sql: WORKFLOW_TABLES,
    },
    Migration {
        from: 5,
        to: 6,
        sql: WORKFLOW_EVENTS_TABLE,
    },
    Migration {
        from: 6,
        to: 7,
        sql: SESSION_WORKSPACE_BINDING_COLUMNS,
    },
    Migration {
        from: 7,
        to: 8,
        sql: PERMISSION_REVISION_SCHEMA,
    },
    Migration {
        from: 8,
        to: 9,
        sql: TOOL_USAGE_TABLES,
    },
    Migration {
        from: 9,
        to: 10,
        sql: PAYLOAD_COMPRESSION_SCHEMA,
    },
    Migration {
        from: 10,
        to: 11,
        sql: SUBAGENT_REQUEST_COLUMNS,
    },
    Migration {
        from: 11,
        to: 12,
        sql: crate::background::TABLES,
    },
    Migration {
        from: 12,
        to: 13,
        sql: WORKFLOW_RECEIPTS_TABLE,
    },
    Migration {
        from: 13,
        to: 14,
        sql: JOB_OWNER_CHECKPOINTS_TABLE,
    },
    Migration {
        from: 14,
        to: 15,
        sql: WORKFLOW_CALLS_ADD_DECISION,
    },
    Migration {
        from: 15,
        to: 16,
        sql: SHELL_DURATIONS_TABLES,
    },
    Migration {
        from: 16,
        to: 17,
        sql: crate::shell_history::TABLES,
    },
    Migration {
        from: 17,
        to: 18,
        sql: crate::background::ARCHIVE_SCHEMA,
    },
    Migration {
        from: 18,
        to: 19,
        sql: crate::messages::SCHEMA,
    },
    Migration {
        from: 19,
        to: 20,
        sql: crate::messages::GROUP_SCHEMA,
    },
    Migration {
        from: 20,
        to: 21,
        sql: crate::automation::TABLES_V21,
    },
    Migration {
        from: 21,
        to: 22,
        sql: AUTOMATION_MESSAGING_SCHEMA,
    },
    Migration {
        from: 22,
        to: 23,
        sql: crate::memory_journal::TABLES_V23,
    },
    Migration {
        from: 23,
        to: 24,
        sql: crate::autopilot::DECISIONS_TABLE_V24,
    },
    Migration {
        from: 24,
        to: 25,
        sql: crate::engine_decisions::TABLE,
    },
    Migration {
        from: 25,
        to: 26,
        sql: SESSION_PURPOSE_USAGE_TABLE,
    },
    Migration {
        from: 26,
        to: 27,
        sql: crate::autopilot::AUDIT_MIGRATION,
    },
    Migration {
        from: 27,
        to: 28,
        sql: crate::goal_log::TABLES,
    },
    Migration {
        from: 28,
        to: 29,
        sql: crate::history_search::TABLES,
    },
    Migration {
        from: 29,
        to: 30,
        sql: source_code_rename::COLUMN_RENAMES,
    },
    Migration {
        from: 30,
        to: 31,
        sql: USAGE_LEDGER_ADD_ACCOUNT,
    },
    Migration {
        from: 31,
        to: 32,
        sql: crate::cache_warming::TABLES_V32,
    },
    Migration {
        from: 32,
        to: 33,
        sql: crate::token_calibration::TABLE,
    },
    Migration {
        from: 33,
        to: 34,
        sql: crate::learning::TABLES,
    },
    Migration {
        from: 34,
        to: 35,
        sql: crate::learning::TRANSCRIPTS,
    },
    Migration {
        from: 35,
        to: 36,
        sql: crate::shell_runs::TABLE_V1,
    },
    Migration {
        from: 36,
        to: 37,
        sql: crate::automation::BUNDLED_SCOPE_MIGRATION,
    },
    Migration {
        from: 37,
        to: 38,
        sql: crate::shell_runs::DROP_V1,
    },
    Migration {
        from: 38,
        to: 39,
        sql: crate::background::TRANSCRIPTS,
    },
    Migration {
        from: 39,
        to: 40,
        sql: crate::engine_decisions::SCREENING_COLUMN,
    },
    Migration {
        from: 40,
        to: 41,
        sql: crate::tool_outputs::SAVED_OUTPUTS_SCHEMA,
    },
    Migration {
        from: 41,
        to: 42,
        sql: USAGE_NO_COST_ESTIMATE_COLUMNS,
    },
    Migration {
        from: 42,
        to: 43,
        sql: crate::shell_runs::HOST_COLUMN,
    },
    Migration {
        from: 43,
        to: media_payloads::MEDIA_SCHEMA,
        sql: "",
    },
    Migration {
        from: 44,
        to: 45,
        sql: crate::automation::SESSION_SCOPE_MIGRATION,
    },
    Migration {
        from: 45,
        to: 46,
        sql: crate::memory_nudges::TABLES,
    },
    Migration {
        from: 46,
        to: 47,
        sql: crate::script_runs::TABLES_V47,
    },
    Migration {
        from: 47,
        to: 48,
        sql: crate::script_runs::STORE_COLUMNS,
    },
    Migration {
        from: 48,
        to: 49,
        sql: DROP_RHAI_RUNS,
    },
    Migration {
        from: 49,
        to: 50,
        sql: crate::automation::DROP_RHAI_AUTOMATIONS,
    },
    Migration {
        from: 50,
        to: 51,
        sql: crate::script_runs::REPORTS_TABLE,
    },
    Migration {
        from: 51,
        to: 52,
        sql: SESSION_ARRANGEMENT_COLUMNS,
    },
    Migration {
        from: 52,
        to: 53,
        sql: CALL_AND_TURN_RECORDS,
    },
    Migration {
        from: 53,
        to: 54,
        sql: crate::commit_origins::TABLE,
    },
    Migration {
        from: 54,
        to: 55,
        sql: crate::board::TABLES,
    },
    Migration {
        from: 55,
        to: prefixed_ids::VERSION,
        sql: "",
    },
    Migration {
        from: prefixed_ids::VERSION,
        to: 57,
        sql: SESSIONS_LISTING_INDEX,
    },
    Migration {
        from: 57,
        to: 58,
        sql: "",
    },
    Migration {
        from: 58,
        to: 59,
        sql: crate::worktree_origins::TABLE,
    },
    Migration {
        from: 59,
        to: 60,
        sql: DROP_WORKFLOWS,
    },
    Migration {
        from: 60,
        to: 61,
        sql: TURN_INVOCATIONS,
    },
    Migration {
        from: 61,
        to: 62,
        sql: "",
    },
    Migration {
        from: 62,
        to: 63,
        sql: crate::browser_profiles::TABLES,
    },
    Migration {
        from: 63,
        to: 64,
        sql: "",
    },
    Migration {
        from: 64,
        to: 65,
        sql: crate::script_runs::CALL_STATE_COLUMNS,
    },
    Migration {
        from: 65,
        to: 66,
        sql: "",
    },
    Migration {
        from: 66,
        to: 67,
        sql: CREDENTIAL_TABLES_SET_ASIDE,
    },
    Migration {
        from: 67,
        to: 68,
        sql: crate::remote_content::TABLE,
    },
    Migration {
        from: 68,
        to: 69,
        sql: USAGE_PLACE_COLUMNS,
    },
    Migration {
        from: 69,
        to: 70,
        sql: crate::apps::TABLES,
    },
    Migration {
        from: 70,
        to: 71,
        sql: "",
    },
    Migration {
        from: 71,
        to: 72,
        sql: crate::apps::ACTIVITY_SCHEMA,
    },
    Migration {
        from: 72,
        to: node_ids::VERSION,
        sql: "",
    },
    Migration {
        from: node_ids::VERSION,
        to: 74,
        sql: crate::apps::SESSION_USES_SCHEMA,
    },
    Migration {
        from: 74,
        to: 75,
        sql: crate::project_registry::TABLES,
    },
    Migration {
        from: 75,
        to: 76,
        sql: SPEED_SAMPLES_TABLES,
    },
    Migration {
        from: 76,
        to: 77,
        sql: crate::memory_collections::TABLES,
    },
    Migration {
        from: 77,
        to: 78,
        sql: crate::memory_placement::TABLES,
    },
    Migration {
        from: 78,
        to: 79,
        sql: crate::memory_collections::GENERATIONS,
    },
    Migration {
        from: 79,
        to: 80,
        sql: crate::speed_samples::RESPONSES_COLUMNS,
    },
    Migration {
        from: 80,
        to: 81,
        sql: crate::memory_collections::USED_HERE,
    },
    Migration {
        from: 81,
        to: peer_names::VERSION,
        sql: "",
    },
    Migration {
        from: peer_names::VERSION,
        to: 83,
        sql: crate::efficiency::TABLES,
    },
    Migration {
        from: 83,
        to: 84,
        sql: crate::messages::CONTROL_SCHEMA,
    },
    Migration {
        from: 84,
        to: PROVIDER_ACCOUNTS_VERSION,
        sql: PROVIDER_ACCOUNT_RENAMES,
    },
    Migration {
        from: PROVIDER_ACCOUNTS_VERSION,
        to: REASONING_ESTIMATED_VERSION,
        sql: crate::efficiency::REASONING_ESTIMATED,
    },
    Migration {
        from: REASONING_ESTIMATED_VERSION,
        to: ENDPOINT_USAGE_VERSION,
        sql: ENDPOINT_USAGE_KEYS,
    },
    Migration {
        from: ENDPOINT_USAGE_VERSION,
        to: AGENT_HOLDER_VERSION,
        sql: crate::agents::HOLDER_SESSION,
    },
    Migration {
        from: AGENT_HOLDER_VERSION,
        to: SESSION_PROJECTIONS_VERSION,
        sql: projections::COLUMNS,
    },
    Migration {
        from: SESSION_PROJECTIONS_VERSION,
        to: COMPUTERS_VERSION,
        sql: crate::computers::TABLES,
    },
    Migration {
        from: COMPUTERS_VERSION,
        to: COMPUTER_LIFECYCLES_VERSION,
        sql: crate::computers::LIFECYCLES,
    },
    Migration {
        from: COMPUTER_LIFECYCLES_VERSION,
        to: HUB_FIREWALL_PROFILES_VERSION,
        sql: crate::computers::HUB_FIREWALL_PROFILES,
    },
    Migration {
        from: HUB_FIREWALL_PROFILES_VERSION,
        to: TEMPLATE_MIRRORS_VERSION,
        sql: crate::computers::TEMPLATE_MIRRORS,
    },
    Migration {
        from: TEMPLATE_MIRRORS_VERSION,
        to: INFERENCE_VERSION,
        sql: crate::usage_ledger::inference::TABLES,
    },
    Migration {
        from: INFERENCE_VERSION,
        to: BOOT_PURPOSE_VERSION,
        sql: crate::computers::BOOT_PURPOSE,
    },
    Migration {
        from: BOOT_PURPOSE_VERSION,
        to: COMPUTER_NODES_VERSION,
        sql: crate::computers::NODE_BINDINGS,
    },
    Migration {
        from: COMPUTER_NODES_VERSION,
        to: NODE_RESTART_VERSION,
        sql: crate::computers::NODE_RESTART,
    },
    Migration {
        from: NODE_RESTART_VERSION,
        to: COMPUTER_HISTORY_VERSION,
        sql: computer_history::TABLES,
    },
    Migration {
        from: COMPUTER_HISTORY_VERSION,
        to: SCHEMA_VERSION,
        sql: spaces::TABLES,
    },
];

/// Schema 87: a named endpoint's spend is filed under `<class>:<name>`, never
/// a provider's slug. The ledger's purpose tells whose spend a row is: a
/// decision call's, or an app's, which only its decisions make, is the
/// decision endpoint's, and an image call's the image backend's. Spend filed
/// under `decision`, the protocol older builds named it by, becomes
/// `decisions:decision`. A session's per-model key moves where the ledger
/// files its `provider/model` under one class of endpoint alone; one a chat
/// model shares, as `openai` serving both does, stays where it is.
const ENDPOINT_USAGE_KEYS: &str = "
CREATE TEMP TABLE endpoint_specs AS
    SELECT provider || '/' || model AS spec,
        max(CASE purpose WHEN 'image' THEN 'images:' WHEN 'decision' THEN 'decisions:'
            WHEN 'app' THEN 'decisions:' END) AS prefix
    FROM usage_ledger WHERE instr(provider, ':') = 0
    GROUP BY provider, model
    HAVING count(DISTINCT CASE purpose WHEN 'image' THEN 'images:' WHEN 'decision' THEN 'decisions:'
            WHEN 'app' THEN 'decisions:' ELSE '' END) = 1
        AND prefix IS NOT NULL;
INSERT INTO model_usage (session_id, model, input_tokens, output_tokens, cache_creation,
        cache_read, cost, subscription_cost, no_cost_estimate)
    SELECT usage.session_id, endpoint_specs.prefix || usage.model, usage.input_tokens,
        usage.output_tokens, usage.cache_creation, usage.cache_read, usage.cost,
        usage.subscription_cost, usage.no_cost_estimate
    FROM model_usage AS usage JOIN temp.endpoint_specs ON endpoint_specs.spec = usage.model
    WHERE true
    ON CONFLICT(session_id, model) DO UPDATE SET
        input_tokens = input_tokens + excluded.input_tokens,
        output_tokens = output_tokens + excluded.output_tokens,
        cache_creation = cache_creation + excluded.cache_creation,
        cache_read = cache_read + excluded.cache_read,
        cost = coalesce(cost + excluded.cost, cost, excluded.cost),
        subscription_cost = coalesce(subscription_cost + excluded.subscription_cost,
            subscription_cost, excluded.subscription_cost),
        no_cost_estimate = max(no_cost_estimate, excluded.no_cost_estimate);
DELETE FROM model_usage WHERE model IN (SELECT spec FROM temp.endpoint_specs);
DROP TABLE temp.endpoint_specs;
INSERT INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, purpose,
        ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read,
        cost, priced_turns, unpriced_turns, project, worktree)
    SELECT bucket_start, CASE purpose WHEN 'image' THEN 'images:' ELSE 'decisions:' END || provider,
        provider_account, model, cwd, purpose, ephemeral, subscription, input_tokens,
        output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns, project,
        worktree
    FROM usage_ledger WHERE purpose IN ('decision', 'app', 'image') AND instr(provider, ':') = 0
    ON CONFLICT(bucket_start, provider, provider_account, model, cwd, purpose, ephemeral,
        subscription) DO UPDATE SET
        input_tokens = input_tokens + excluded.input_tokens,
        output_tokens = output_tokens + excluded.output_tokens,
        cache_creation = cache_creation + excluded.cache_creation,
        cache_read = cache_read + excluded.cache_read,
        cost = cost + excluded.cost,
        priced_turns = priced_turns + excluded.priced_turns,
        unpriced_turns = unpriced_turns + excluded.unpriced_turns;
DELETE FROM usage_ledger WHERE purpose IN ('decision', 'app', 'image') AND instr(provider, ':') = 0;
";

/// Schema 85: credentials are provider accounts again. Only names change, so
/// each table and column is renamed in place.
const PROVIDER_ACCOUNT_RENAMES: &str = "
ALTER TABLE credential_health RENAME TO provider_account_health;
ALTER TABLE provider_account_health RENAME COLUMN credential TO provider_account;
ALTER TABLE credential_switches RENAME TO provider_account_switches;
ALTER TABLE provider_account_switches RENAME COLUMN from_credential TO from_provider_account;
ALTER TABLE provider_account_switches RENAME COLUMN to_credential TO to_provider_account;
ALTER TABLE usage_ledger RENAME COLUMN credential TO provider_account;
ALTER TABLE cache_warm_episodes RENAME COLUMN credential TO provider_account;
";

/// Schema 67: provider accounts are now credentials. Every table that named one
/// is set aside here, created again from its current definition, and refilled
/// by position by [`CREDENTIAL_TABLES_REFILL`], since only names changed.
const CREDENTIAL_TABLES_SET_ASIDE: &str = "
ALTER TABLE usage_ledger RENAME TO usage_ledger_v66;
DROP INDEX cache_warm_episodes_session;
ALTER TABLE cache_warm_episodes RENAME TO cache_warm_episodes_v66;
";
const CREDENTIAL_TABLES_REFILL: &str = "
INSERT INTO credential_health SELECT * FROM account_health;
DROP TABLE account_health;
INSERT INTO credential_switches SELECT * FROM account_switches;
DROP TABLE account_switches;
INSERT INTO usage_ledger SELECT * FROM usage_ledger_v66;
DROP TABLE usage_ledger_v66;
INSERT INTO cache_warm_episodes SELECT * FROM cache_warm_episodes_v66;
DROP TABLE cache_warm_episodes_v66;
";

/// Schema 49: workflows run as TypeScript, and a Rhai run (language version 1)
/// can never resume. Its call rows were the Rhai journal, so they go for every
/// Rhai run; a run that had not completed goes whole.
const DROP_RHAI_RUNS: &str = "
DELETE FROM workflow_calls
    WHERE run_id IN (SELECT run_id FROM workflow_runs WHERE language_version = 1);
DELETE FROM workflow_run_events
    WHERE run_id IN (SELECT run_id FROM workflow_runs
        WHERE language_version = 1 AND status <> 'completed');
DELETE FROM workflow_receipts
    WHERE run_id IN (SELECT run_id FROM workflow_runs
        WHERE language_version = 1 AND status <> 'completed');
DELETE FROM workflow_runs WHERE language_version = 1 AND status <> 'completed';
";

/// Schema 60 drops the run tables and every row that names a run, a run
/// trigger or action, scratch cleanup, or run trust, children first. A firing
/// goes whole when its trigger, its event, or any of its actions is one this
/// build cannot read. The automation and script tables are then rebuilt so
/// their CHECKs refuse the dropped values.
const DROP_WORKFLOWS: &str = concat!(
    "
CREATE TEMP TABLE dropped_firings AS
    SELECT fire_id FROM automation_firings
        WHERE trigger_kind = 'workflow_finished'
            OR json_extract(event, '$.started_by.kind') = 'workflow'
    UNION SELECT fire_id FROM automation_actions WHERE kind = 'start_workflow';
DELETE FROM automation_actions WHERE fire_id IN (SELECT fire_id FROM temp.dropped_firings);
DELETE FROM automation_firings WHERE fire_id IN (SELECT fire_id FROM temp.dropped_firings);
DROP TABLE temp.dropped_firings;
DELETE FROM script_calls
    WHERE run_id IN (SELECT run_id FROM script_runs WHERE surface = 'workflow');
DELETE FROM script_reports
    WHERE run_id IN (SELECT run_id FROM script_runs WHERE surface = 'workflow');
DELETE FROM script_runs WHERE surface = 'workflow';
DELETE FROM cleanup_jobs WHERE kind = 'workflow_scratch';
DELETE FROM state WHERE key = 'workflow.trust';
DROP TABLE workflow_receipts;
DROP TABLE workflow_run_events;
DROP TABLE workflow_calls;
DROP TABLE workflow_runs;
",
    crate::automation::rebuild_firings!(
        current,
        current,
        "automation_firings_v59",
        "automation_actions_v59"
    ),
    crate::script_runs::rebuild_runs!(v70, "v59")
);

/// Schema 57's listing index, which schema 66 rebuilds without the workspace
/// source.
const SESSIONS_LISTING_INDEX: &str = r#"
CREATE INDEX sessions_listing ON sessions(
    workspace_source, updated_at DESC, id DESC, cwd, title, model, pin_order,
    archived_at, write_version
);
"#;
/// Schema 66: every session is local, so the columns that told a remote
/// workspace apart go, and the listing index (every column a list of sessions
/// reads, so listing them scans it instead of the rows with their large
/// columns) is rebuilt without them. Each column is dropped on its own rather
/// than by rebuilding the table: migrations run with foreign keys on, so
/// dropping a copied `sessions` would cascade into every table that hangs off it.
const LOCAL_SESSIONS_SCHEMA: &str = r#"
DROP INDEX sessions_listing;
DROP INDEX sessions_workspace_updated;
ALTER TABLE sessions DROP COLUMN workspace_cursor_label;
ALTER TABLE sessions DROP COLUMN workspace_cursor;
ALTER TABLE sessions DROP COLUMN workspace_project;
ALTER TABLE sessions DROP COLUMN workspace_principal;
ALTER TABLE sessions DROP COLUMN workspace_authority;
ALTER TABLE sessions DROP COLUMN workspace_source;
CREATE INDEX sessions_listing ON sessions(
    updated_at DESC, id DESC, cwd, title, model, pin_order, archived_at, write_version
);
"#;
const LISTING_FINGERPRINT_QUERY: &str = "SELECT id, title, cwd, model, pin_order, archived_at \
     FROM sessions ORDER BY updated_at DESC, id DESC";
const OUTSIDE_GENERAL_QUERY: &str = "SELECT id, space_id FROM sessions WHERE space_id IS NOT ?1";
const LOCAL_SESSION_LOCATIONS_QUERY: &str = "SELECT id, title, cwd, updated_at, write_version FROM sessions \
     WHERE ?1 IS NULL OR cwd = ?1 ORDER BY updated_at DESC, id DESC";
/// Looks the space up once the page is cut: `sessions_listing` does not hold it,
/// so the inner query would read every session's row for it.
const LOCAL_SESSION_PAGE_QUERY: &str = "SELECT page.*, \
     (SELECT space_id FROM sessions WHERE id = page.id) FROM \
     (SELECT id, title, cwd, model, updated_at, pin_order, archived_at FROM sessions \
      WHERE (?1 IS NULL OR cwd = ?1) \
      AND (archived_at IS NOT NULL) = ?2 \
      AND (?4 IS NULL OR (pin_order IS NULL) > (?3 IS NULL) \
       OR ((pin_order IS NULL) = (?3 IS NULL) AND (coalesce(pin_order, 0) > coalesce(?3, 0) \
        OR (coalesce(pin_order, 0) = coalesce(?3, 0) \
         AND (updated_at < ?4 OR (updated_at = ?4 AND id < ?5)))))) \
      ORDER BY pin_order IS NULL, pin_order, updated_at DESC, id DESC LIMIT ?6) AS page";

/// How a call went, as [`ToolCallRecord`] JSON beside the output it produced,
/// and what each user turn spent and how long it took, keyed by the id of
/// the message that prompted it. A call stored before the record existed has
/// `NULL`, and a turn from then no row, so a reload states nothing of either.
/// The record is written by this crate alone, so its validity is its
/// serializer's; one this build cannot read loads as no record.
const CALL_AND_TURN_RECORDS: &str = r#"
ALTER TABLE tool_outputs ADD COLUMN record TEXT;
CREATE TABLE turn_totals (
    session_id                  BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    prompt_id                   BLOB NOT NULL,
    input_tokens                INTEGER NOT NULL,
    output_tokens               INTEGER NOT NULL,
    cache_creation_input_tokens INTEGER NOT NULL,
    cache_read_input_tokens     INTEGER NOT NULL,
    cost_usd                    REAL,
    model                       TEXT NOT NULL,
    provider                    TEXT NOT NULL,
    duration_ms                 INTEGER,
    PRIMARY KEY(session_id, prompt_id)
) STRICT, WITHOUT ROWID;
"#;

/// Which subagent run a turn belongs to: `NULL` for a turn of the main
/// conversation, the run's invocation id for a turn of a subagent. A prompt
/// id names one message, so it stays the key.
const TURN_INVOCATIONS: &str = r#"
ALTER TABLE turn_totals ADD COLUMN invocation_id TEXT;
"#;

/// Which automation sent a message for its session, a stamp ordering every
/// insert and state change of group work that is never reused, and the
/// delivery a consuming firing keeps from its session.
const AUTOMATION_MESSAGING_SCHEMA: &str = concat!(
    r#"
ALTER TABLE messages ADD COLUMN sender_automation TEXT;
CREATE INDEX messages_publisher ON messages(sender_session, seq) WHERE kind = 'topic';
CREATE TABLE work_change_clock (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    changed INTEGER NOT NULL CHECK (changed >= 0)
) STRICT;
ALTER TABLE group_work ADD COLUMN changed INTEGER NOT NULL DEFAULT 0;
UPDATE group_work SET changed = id;
INSERT INTO work_change_clock (id, changed) SELECT 1, coalesce(max(changed), 0) FROM group_work;
CREATE UNIQUE INDEX group_work_changed ON group_work(changed);
CREATE TRIGGER group_work_insert_changed AFTER INSERT ON group_work BEGIN
    UPDATE work_change_clock SET changed = changed + 1 WHERE id = 1;
    UPDATE group_work SET changed = (SELECT changed FROM work_change_clock WHERE id = 1)
    WHERE id = NEW.id;
END;
CREATE TRIGGER group_work_state_changed AFTER UPDATE OF state ON group_work
WHEN OLD.state IS NOT NEW.state BEGIN
    UPDATE work_change_clock SET changed = changed + 1 WHERE id = 1;
    UPDATE group_work SET changed = (SELECT changed FROM work_change_clock WHERE id = 1)
    WHERE id = NEW.id;
END;
"#,
    crate::automation::firing_delivery_column!()
);

const JOB_OWNER_CHECKPOINTS_TABLE: &str = r#"
CREATE TABLE job_owner_checkpoints (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    invocation_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    payload BLOB NOT NULL,
    byte_count INTEGER NOT NULL CHECK(byte_count >= 0),
    PRIMARY KEY(session_id, invocation_id)
) STRICT, WITHOUT ROWID;
"#;
const SESSION_OWNER_CHECKPOINT_BYTES: &str = "coalesce((SELECT sum(byte_count + length(CAST(invocation_id AS BLOB)) + length(CAST(task_id AS BLOB))) FROM job_owner_checkpoints WHERE session_id = sessions.id), 0)";

/// What a task's own requests carried, so a restored task footer names the
/// level it ran at rather than the session's. The table is rebuilt rather than
/// altered because `ALTER TABLE ADD COLUMN` appends past the table constraints,
/// and a migrated schema has to read back byte for byte as a fresh one.
const SUBAGENT_REQUEST_COLUMNS: &str = r#"
ALTER TABLE subagents RENAME TO subagents_v10;

CREATE TABLE subagents (
    session_id         BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ordinal            INTEGER NOT NULL,
    tool_use_id        TEXT NOT NULL,
    parent_tool_use_id TEXT,
    root_tool_use_id   TEXT,
    name               TEXT NOT NULL,
    model              TEXT,
    outcome            TEXT CHECK(outcome IS NULL OR outcome IN ('unknown', 'done', 'killed', 'error')),
    thinking           TEXT,
    fast               INTEGER NOT NULL DEFAULT 0 CHECK(fast IN (0, 1)),
    PRIMARY KEY(session_id, ordinal),
    UNIQUE(session_id, tool_use_id)
) STRICT, WITHOUT ROWID;

INSERT INTO subagents (
    session_id, ordinal, tool_use_id, parent_tool_use_id, root_tool_use_id, name, model, outcome
)
SELECT session_id, ordinal, tool_use_id, parent_tool_use_id, root_tool_use_id, name, model, outcome
FROM subagents_v10;

DROP TABLE subagents_v10;
"#;

const PERMISSION_REVISION_SCHEMA: &str = r#"
ALTER TABLE sessions ADD COLUMN permission_generation INTEGER NOT NULL DEFAULT 0 CHECK(permission_generation >= 0);
ALTER TABLE sessions ADD COLUMN permission_lineage TEXT NOT NULL DEFAULT '';
UPDATE sessions SET permission_lineage = lower(hex(randomblob(16)));

CREATE TABLE permission_clock (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    store_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation >= 0),
    persistent_generation INTEGER NOT NULL CHECK(persistent_generation >= 0)
) STRICT;
INSERT INTO permission_clock VALUES (1, lower(hex(randomblob(16))), 0, 0);

CREATE TABLE permission_receipts (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    operation_id BLOB NOT NULL UNIQUE CHECK(length(operation_id) = 16),
    fingerprint TEXT NOT NULL,
    receipt TEXT NOT NULL CHECK(json_valid(receipt))
) STRICT;

CREATE TRIGGER permission_state_insert AFTER INSERT ON state
WHEN NEW.scope = 'global' AND NEW.key = 'permission.rules'
BEGIN
    UPDATE permission_clock SET generation = generation + 1, persistent_generation = persistent_generation + 1;
END;
CREATE TRIGGER permission_state_update AFTER UPDATE OF value ON state
WHEN NEW.scope = 'global' AND NEW.key = 'permission.rules' AND OLD.value IS NOT NEW.value
BEGIN
    UPDATE permission_clock SET generation = generation + 1, persistent_generation = persistent_generation + 1;
END;
CREATE TRIGGER permission_state_delete AFTER DELETE ON state
WHEN OLD.scope = 'global' AND OLD.key = 'permission.rules'
BEGIN
    UPDATE permission_clock SET generation = generation + 1, persistent_generation = persistent_generation + 1;
END;
CREATE TRIGGER permission_session_insert AFTER INSERT ON sessions
BEGIN
    UPDATE sessions SET permission_lineage = lower(hex(randomblob(16))) WHERE id = NEW.id;
    UPDATE permission_clock SET generation = generation + 1;
END;
CREATE TRIGGER permission_session_update AFTER UPDATE OF metadata, cwd, workspace_binding ON sessions
WHEN coalesce(OLD.metadata -> '$.structured_permission_rules', '[]')
        IS NOT coalesce(NEW.metadata -> '$.structured_permission_rules', '[]')
    OR OLD.cwd IS NOT NEW.cwd OR OLD.workspace_binding IS NOT NEW.workspace_binding
BEGIN
    UPDATE sessions SET permission_generation = permission_generation + 1 WHERE id = NEW.id;
    UPDATE permission_clock SET generation = generation + 1;
END;
CREATE TRIGGER permission_session_delete AFTER DELETE ON sessions
BEGIN
    UPDATE permission_clock SET generation = generation + 1;
END;
"#;

const SESSION_WORKSPACE_BINDING_COLUMNS: &str = r#"
ALTER TABLE sessions ADD COLUMN workspace_binding TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(workspace_binding));
ALTER TABLE sessions ADD COLUMN workspace_source TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN workspace_authority TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN workspace_principal TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN workspace_project TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN workspace_cursor TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN workspace_cursor_label TEXT;
CREATE INDEX sessions_workspace_updated ON sessions(
    workspace_source, workspace_authority, workspace_principal,
    workspace_project, workspace_cursor, updated_at DESC, id DESC
);
"#;

// Session state in this schema is canonical. The one exception is
// `usage_ledger`, which is a second durable representation on purpose: its
// retention is bounded by time rather than by session count, and its recovery
// semantics are that it is never read to establish session correctness.
const SCHEMA: &str = r#"
CREATE TABLE sessions (
    id                  BLOB PRIMARY KEY CHECK(length(id) = 16),
    format_version      INTEGER NOT NULL,
    title               TEXT NOT NULL,
    cwd                 TEXT NOT NULL,
    model               TEXT NOT NULL,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL,
    write_version        INTEGER NOT NULL DEFAULT 0,
    logical_bytes        INTEGER NOT NULL DEFAULT 0,
    history_item_count   INTEGER NOT NULL DEFAULT 0,
    tool_output_count    INTEGER NOT NULL DEFAULT 0,
    subagent_item_count  INTEGER NOT NULL DEFAULT 0,
    token_usage          TEXT NOT NULL CHECK(json_valid(token_usage)),
    metadata             TEXT NOT NULL CHECK(json_valid(metadata)),
    workspace_binding    TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(workspace_binding)),
    workspace_source     TEXT NOT NULL DEFAULT '',
    workspace_authority  TEXT NOT NULL DEFAULT '',
    workspace_principal  TEXT NOT NULL DEFAULT '',
    workspace_project    TEXT NOT NULL DEFAULT '',
    workspace_cursor     TEXT NOT NULL DEFAULT '',
    workspace_cursor_label TEXT,
    last_opened_at       INTEGER,
    pinned               INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0, 1)),
    trimmed_at           INTEGER
) STRICT;

CREATE INDEX sessions_cwd_updated
    ON sessions(cwd, updated_at DESC, id DESC);

CREATE INDEX sessions_workspace_updated ON sessions(
    workspace_source, workspace_authority, workspace_principal,
    workspace_project, workspace_cursor, updated_at DESC, id DESC
);

CREATE TABLE state (
    scope      TEXT NOT NULL,
    key        TEXT NOT NULL,
    value      TEXT NOT NULL CHECK(json_valid(value)),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY(scope, key)
) STRICT, WITHOUT ROWID;

CREATE TABLE main_history_items (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ordinal    INTEGER NOT NULL,
    payload    BLOB NOT NULL,
    byte_count INTEGER NOT NULL,
    PRIMARY KEY(session_id, ordinal)
) STRICT, WITHOUT ROWID;

CREATE TABLE tool_outputs (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    tool_id    TEXT NOT NULL,
    payload    BLOB NOT NULL,
    byte_count INTEGER NOT NULL,
    PRIMARY KEY(session_id, tool_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE subagent_streams (
    session_id  BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    subagent_id TEXT NOT NULL,
    task_spec   TEXT CHECK(task_spec IS NULL OR json_valid(task_spec)),
    PRIMARY KEY(session_id, subagent_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE subagent_history_items (
    session_id  BLOB NOT NULL,
    subagent_id TEXT NOT NULL,
    ordinal     INTEGER NOT NULL,
    payload     BLOB NOT NULL,
    byte_count  INTEGER NOT NULL,
    PRIMARY KEY(session_id, subagent_id, ordinal),
    FOREIGN KEY(session_id, subagent_id)
        REFERENCES subagent_streams(session_id, subagent_id)
        ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE subagents (
    session_id         BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ordinal            INTEGER NOT NULL,
    tool_use_id        TEXT NOT NULL,
    parent_tool_use_id TEXT,
    root_tool_use_id   TEXT,
    name               TEXT NOT NULL,
    model              TEXT,
    outcome            TEXT CHECK(outcome IS NULL OR outcome IN ('unknown', 'done', 'killed', 'error')),
    thinking           TEXT,
    fast               INTEGER NOT NULL DEFAULT 0 CHECK(fast IN (0, 1)),
    PRIMARY KEY(session_id, ordinal),
    UNIQUE(session_id, tool_use_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE model_usage (
    session_id        BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    model             TEXT NOT NULL,
    input_tokens      INTEGER NOT NULL,
    output_tokens     INTEGER NOT NULL,
    cache_creation    INTEGER NOT NULL,
    cache_read        INTEGER NOT NULL,
    cost              REAL,
    subscription_cost REAL,
    PRIMARY KEY(session_id, model)
) STRICT, WITHOUT ROWID;

CREATE TABLE session_tombstones (
    session_id      BLOB PRIMARY KEY CHECK(length(session_id) = 16),
    deleted_version INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE cleanup_jobs (
    id              INTEGER PRIMARY KEY,
    session_id      BLOB NOT NULL CHECK(length(session_id) = 16),
    kind            TEXT NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_ms INTEGER NOT NULL,
    last_error      TEXT,
    UNIQUE(session_id, kind)
) STRICT;

CREATE TABLE pending_archives (
    session_id            BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    expected_write_version INTEGER NOT NULL,
    pending_name          TEXT NOT NULL,
    byte_count            INTEGER NOT NULL,
    PRIMARY KEY(session_id, pending_name)
) STRICT, WITHOUT ROWID;
"#;

/// What a fresh database gets: every migration already folded in.
fn full_schema() -> String {
    format!(
        "{SCHEMA}{usage_ledger}{PERMISSION_REVISION_SCHEMA}{TOOL_USAGE_TABLES}{JOB_OWNER_CHECKPOINTS_TABLE}{}{}{}{}{}{}{}{}{AUTOMATION_MESSAGING_SCHEMA}{}{}{}{SESSION_PURPOSE_USAGE_TABLE}{}{}{}{}{}{}{}{}{}{}{}{USAGE_NO_COST_ESTIMATE_COLUMNS}{}{}{}{}{}{SESSION_ARRANGEMENT_COLUMNS}{CALL_AND_TURN_RECORDS}{}{}{SESSIONS_LISTING_INDEX}{}{}{TURN_INVOCATIONS}{}{}{}{}{}{LOCAL_SESSIONS_SCHEMA}{}{USAGE_PLACE_COLUMNS}{}{}{}{}{}{SPEED_SAMPLES_TABLES}{}",
        crate::background::TABLES,
        crate::shell_history::TABLES,
        crate::background::ARCHIVE_SCHEMA,
        crate::messages::SCHEMA,
        crate::decision_log::SCHEMA,
        crate::messages::GROUP_SCHEMA,
        crate::automation::TABLES,
        crate::memory_journal::TABLES,
        crate::autopilot::TABLES,
        crate::engine_decisions::TABLE,
        crate::goal_log::TABLES,
        crate::history_search::TABLES,
        provider_account_names(crate::provider_accounts::health::TABLE_V67),
        provider_account_names(crate::provider_account_switches::TABLE_V67),
        provider_account_names(crate::cache_warming::TABLES),
        crate::token_calibration::TABLE,
        crate::learning::TABLES,
        crate::learning::TRANSCRIPTS,
        crate::shell_runs::TABLE,
        crate::background::TRANSCRIPTS,
        crate::engine_decisions::SCREENING_COLUMN,
        crate::tool_outputs::SAVED_OUTPUTS_SCHEMA,
        crate::shell_runs::HOST_COLUMN,
        crate::memory_nudges::TABLES,
        crate::script_runs::TABLES,
        crate::script_runs::STORE_COLUMNS,
        crate::script_runs::REPORTS_TABLE,
        crate::commit_origins::TABLE,
        crate::board::TABLES,
        MESSAGING_SCHEMA.concat(),
        crate::worktree_origins::TABLE,
        MEMORY_SCHEMA.concat(),
        crate::browser_profiles::TABLES,
        MAIL_REQUESTS_SCHEMA.concat(),
        crate::script_runs::CALL_STATE_COLUMNS,
        crate::messages::COMMISSION_ANSWER_SCHEMA,
        crate::remote_content::TABLE,
        crate::apps::TABLES,
        HOOKS_SCHEMA.concat(),
        crate::apps::ACTIVITY_SCHEMA,
        crate::apps::SESSION_USES_SCHEMA,
        crate::project_registry::TABLES,
        [
            crate::memory_collections::TABLES,
            crate::memory_placement::TABLES,
            crate::memory_collections::GENERATIONS,
            crate::speed_samples::RESPONSES_COLUMNS,
            crate::memory_collections::USED_HERE,
            crate::efficiency::TABLES,
            crate::messages::CONTROL_SCHEMA,
            crate::efficiency::REASONING_ESTIMATED,
            crate::agents::HOLDER_SESSION,
            projections::COLUMNS,
            crate::computers::TABLES,
            crate::computers::LIFECYCLES,
            crate::computers::HUB_FIREWALL_PROFILES,
            crate::computers::TEMPLATE_MIRRORS,
            crate::usage_ledger::inference::TABLES,
            crate::computers::BOOT_PURPOSE,
            crate::computers::NODE_BINDINGS,
            crate::computers::NODE_RESTART,
            computer_history::TABLES,
            spaces::TABLES,
        ]
        .concat(),
        usage_ledger = provider_account_names(USAGE_LEDGER_TABLE),
    )
}

/// `sql` as schema 85's renames leave it, written as SQLite writes a rename: a
/// renamed table's name quoted, a renamed column's bare. A fresh database
/// creates the tables that way, since each rename parses the whole schema.
fn provider_account_names(sql: &str) -> String {
    sql.replace(
        "TABLE credential_health",
        "TABLE \"provider_account_health\"",
    )
    .replace(
        "TABLE credential_switches",
        "TABLE \"provider_account_switches\"",
    )
    .replace("credential", "provider_account")
}

/// What schema 71 runs: the automation rows go and the hook tables take their place.
const HOOKS_SCHEMA: [&str; 2] = [crate::hooks::AUTOMATIONS_TO_HOOKS, crate::hooks::TABLES];

/// What schema 58 adds for agent messaging, in order.
const MESSAGING_SCHEMA: [&str; 10] = [
    crate::messages::PROVENANCE_COLUMNS,
    crate::mail_ingress::TABLES,
    crate::agents::TABLES,
    crate::mail::TABLES,
    crate::mail_journal::TABLE,
    crate::chains::TABLES,
    crate::messages::COMMISSION_GROUP_SCHEMA,
    crate::messages::COMMISSIONS_TABLE,
    crate::mail_events::TABLES,
    crate::commission_spans::TABLE,
];

/// What schema 64 adds: retry keys, which replace schema 58's request ids,
/// and topic threads.
const MAIL_REQUESTS_SCHEMA: [&str; 2] = [
    crate::messages::requests::TABLE,
    crate::messages::THREAD_COLUMNS,
];
const DROP_MAIL_IDEMPOTENCY: &str = "DROP TABLE mail_idempotency;";

/// What schema 62 adds for memory, in order: learning run outcomes, dreams,
/// the topic index, summary watermarks, and hub sync.
const MEMORY_SCHEMA: [&str; 5] = [
    crate::learning::RUN_OUTCOME_COLUMNS,
    crate::memory_groups::DREAM_SCHEMA,
    crate::memory_index::TABLE,
    crate::memory_journal::WATERMARKS,
    crate::memory_sync::TABLES,
];

/// [`MEMORY_SCHEMA`] for a database at schema 61, which also rebuilds the
/// journal's entries with their provenance and dates each built summary line
/// by the entries written before it.
const MEMORY_MIGRATION: [&str; 6] = [
    crate::learning::RUN_OUTCOME_COLUMNS,
    crate::memory_journal::PROVENANCE_MIGRATION,
    crate::memory_groups::DREAM_SCHEMA,
    crate::memory_index::TABLE,
    crate::memory_journal::WATERMARKS_MIGRATION,
    crate::memory_sync::TABLES,
];

/// One turn on its way into [`usage_ledger`](USAGE_LEDGER_TABLE). Borrowed
/// because the caller already owns every string and this runs per turn.
pub struct LedgerEntry<'a> {
    pub bucket_start: i64,
    pub provider: &'a str,
    /// Empty when no named account answered.
    pub provider_account: &'a str,
    pub model: &'a str,
    pub cwd: &'a str,
    pub purpose: LedgerPurpose,
    pub ephemeral: bool,
    pub subscription: bool,
    pub usage: StoredTokenUsage,
    pub cost: Option<f64>,
}

/// Tool activity on its way into [`tool_ledger`](TOOL_USAGE_TABLES), either one
/// finished call or a whole bucket being moved between projects. Borrowed for
/// the same reason [`LedgerEntry`] is: this runs per call.
pub struct ToolLedgerEntry<'a> {
    pub bucket_start: i64,
    pub tool: &'a str,
    pub source: &'a str,
    pub cwd: &'a str,
    pub outcome: ToolOutcome,
    pub calls: u64,
    pub duration_ms: u64,
    pub tokens: u64,
    pub latency: &'a Latency,
}

/// One accumulated hour of one tool's calls that ended one way. Counters are
/// `u64` for the same reason [`UsageBucket`]'s are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolBucket {
    pub bucket_start: i64,
    pub tool: String,
    pub source: String,
    pub cwd: String,
    pub outcome: ToolOutcome,
    pub calls: u64,
    pub duration_ms: u64,
    pub tokens: u64,
    pub latency: Latency,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryReadLimits {
    pub max_sessions: usize,
    pub max_rows: usize,
    pub max_bytes: usize,
    pub max_row_bytes: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct HistoryReadReport {
    pub sessions: usize,
    pub rows: usize,
    pub bytes: usize,
    pub oversized_rows: usize,
    pub invalid_records: usize,
    pub max_rows_per_session: Option<usize>,
    pub session_row_cutoffs: usize,
    pub per_session: Vec<HistorySessionReadReport>,
    pub truncated: bool,
    pub stopped: bool,
}

#[derive(Debug, Serialize)]
pub struct HistorySessionReadReport {
    pub session_id: SessionId,
    pub rows: usize,
    pub bytes: usize,
    pub row_cutoff: bool,
}

/// Borrowed, bounded JSON with source identity. The timestamp is the history
/// UUIDv7 creation time, not an execution time; cwd is the session's current value.
pub struct HistoryRecord<'a> {
    pub session_id: SessionId,
    pub current_cwd: &'a str,
    pub subagent_id: Option<&'a str>,
    pub ordinal: u64,
    pub history_id: ItemId,
    pub timestamp_ms: u64,
    pub payload: &'a Value,
}

/// One accumulated hour of spend. Counters are `u64` because a lifetime total
/// outgrows the `u32` a single session's counters use.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageBucket {
    pub bucket_start: i64,
    pub provider: String,
    /// Empty when unknown, which every bucket from before accounts is.
    pub provider_account: String,
    pub model: String,
    pub cwd: String,
    /// See [`crate::usage_place::Place`].
    pub project: String,
    pub worktree: String,
    pub purpose: String,
    pub ephemeral: bool,
    pub subscription: bool,
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    pub cost: f64,
    pub priced_turns: u64,
    pub unpriced_turns: u64,
}

#[derive(Debug, Clone)]
pub struct SessionCursor {
    session_id: SessionId,
    write_version: i64,
    lineage: Arc<AtomicI64>,
    saved_epoch: u64,
    saved_rewrites: u64,
    saved_history_count: usize,
    saved_outputs: SavedOutputs,
    saved_subagent_counts: HashMap<String, usize>,
    logical_bytes: usize,
    root_bytes: usize,
    task_spec_bytes: usize,
    digests: RowDigests,
}

type RowDigest = [u8; 32];

/// The tool outputs a save left stored: the ids of those the session held in memory or could
/// not read, and the unread set it held then, shared rather than copied. A session whose unread
/// set is still that one has neither read in nor dropped any of them since.
#[derive(Debug, Clone)]
struct SavedOutputs {
    read: HashSet<String>,
    unread: Arc<Deferred>,
}

impl SavedOutputs {
    fn contains(&self, id: &str) -> bool {
        self.read.contains(id) || self.unread.tool_outputs.contains(id)
    }

    fn unread_unchanged<M, U, T>(&self, session: &Session<M, U, T>) -> bool {
        Arc::ptr_eq(&self.unread, &session.deferred)
    }
}

/// What a save replaces in place rather than appends since its cursor, read
/// from the session's rewrite stamps. Empty for a plain delta. The tool
/// outputs and streams are stored ones whose rows go, replaced or removed.
struct RewriteTargets {
    history: bool,
    tool_outputs: HashSet<String>,
    streams: HashSet<String>,
}

/// What the rows a delta save would otherwise rewrite whole held when last
/// written, so an unchanged stream spec or auxiliary table is not rewritten
/// under the write lock. `None` auxiliary means unknown and always writes.
#[derive(Debug, Clone, PartialEq)]
struct RowDigests {
    task_specs: HashMap<String, Option<RowDigest>>,
    auxiliary: Option<RowDigest>,
    /// Kept whole rather than digested: a turn's row is smaller than its
    /// encoding, and only the turn under way changes between saves. Each
    /// turn is listed with the subagent run it belongs to, `None` for the
    /// main conversation's.
    turn_totals: HashMap<MessageId, (Option<String>, TurnTotals)>,
}

#[derive(Debug)]
pub struct SessionRecreation {
    session_id: SessionId,
    deleted_write_version: i64,
    removed_existing: bool,
    permissions: Option<String>,
    permission_generation: u64,
    /// The space it was in, which somebody may have moved it to since its writer
    /// read it.
    space: Option<SpaceId>,
}

impl SessionRecreation {
    pub(super) fn removed_existing(&self) -> bool {
        self.removed_existing
    }
}

pub struct SessionDatabase {
    connection: Connection,
    state_dir: StateDir,
    /// What runs the `change_records` jobs and the store sweep. The
    /// registered stores, except in tests, which supply their own.
    pub(super) change_stores: Option<Arc<dyn ChangeStores>>,
    _migration_lock: File,
}

/// What the file itself costs on disk, with none of the surveying `stats`
/// does. A writer polls this after every commit, and the snapshot tree
/// `stats` walks holds six-figure file counts on a long-lived state
/// directory, which turns a survey per save into most of a second.
#[derive(Debug, Clone, Serialize)]
pub struct SessionFileBytes {
    pub database: u64,
    pub wal: u64,
    pub shm: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionStorageStats {
    pub database_bytes: u64,
    pub wal_bytes: u64,
    pub shm_bytes: u64,
    pub page_size: u64,
    pub page_count: u64,
    pub freelist_count: u64,
    pub auto_vacuum: i64,
    pub schema_version: i64,
    pub session_count: u64,
    pub pinned_count: u64,
    pub trimmed_count: u64,
    pub history_item_count: u64,
    pub tool_output_count: u64,
    pub subagent_item_count: u64,
    pub logical_bytes: u64,
    pub hook_firing_count: u64,
    pub hook_action_count: u64,
    pub hook_bytes: u64,
    pub background_invocation_count: u64,
    pub background_bytes: u64,
    /// Saved full tool outputs, with their uncompressed size. The database
    /// bytes already include what they occupy.
    pub saved_output_count: u64,
    pub saved_output_bytes: u64,
    /// What the local change record stores occupy.
    pub snapshot_bytes: u64,
    pub archive_bytes: u64,
    /// The images and PDFs in the media store, outside the database.
    pub media_files: u64,
    pub media_bytes: u64,
    pub pending_cleanup_jobs: u64,
}

/// What one trim released. Row bytes are exact; artifact bytes are measured
/// before deletion and describe files the cleanup jobs then remove.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TrimReport {
    pub tool_output_rows: u64,
    pub tool_output_row_bytes: u64,
    pub hook_firing_rows: u64,
    pub hook_action_rows: u64,
    pub hook_source_rows: u64,
    pub hook_bytes: u64,
    pub saved_output_rows: u64,
    pub saved_output_bytes: u64,
    pub artifact_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CheckpointResult {
    pub busy: bool,
    /// `None` when another connection held the checkpoint lock, or no WAL was
    /// open, so SQLite could not read the log.
    pub frames: Option<WalFrames>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WalFrames {
    pub logged: u64,
    pub checkpointed: u64,
}

/// Why a cleanup job may run. `Stale` means the session was written after
/// its trim or was recreated, so the job must be dropped rather than run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CleanupGuard {
    Deleted,
    Trimmed,
    Stale,
}

struct SerializedRoot {
    token_usage: String,
    metadata: String,
    workspace_binding: String,
}

struct SerializedSession {
    root: SerializedRoot,
    messages: Vec<PreparedHistory>,
    tool_outputs: Vec<(String, PreparedPayload)>,
    subagent_messages: Vec<(String, PreparedStream)>,
    task_specs: HashMap<String, String>,
    logical_bytes: usize,
}

/// A child row compressed before `BEGIN IMMEDIATE`, so the write lock covers
/// only binding. `bytes` is the uncompressed length `byte_count` stores.
struct PreparedPayload {
    stored: Vec<u8>,
    bytes: usize,
}

/// A main history row with the receipts it implies, read before the
/// transaction. Receipt validation that needs the database stays inside it.
struct PreparedHistory {
    payload: PreparedPayload,
    task_event: Option<Value>,
    hook_delivery: Option<(String, u64)>,
}

/// A synced pre-commit recovery export. The pending name is versioned and
/// restart-reconciled so process death cannot accumulate final archives or
/// consume retention for a rolled-back rewrite.
struct PreparedArchive {
    session_id: SessionId,
    expected_write_version: i64,
    pending_name: String,
    pending_path: PathBuf,
    bytes: u64,
    cleanup_on_drop: bool,
}

struct RootRow {
    format_version: u32,
    title: String,
    cwd: String,
    model: String,
    created_at: u64,
    updated_at: u64,
    write_version: i64,
    logical_bytes: usize,
    history_item_count: usize,
    tool_output_count: usize,
    subagent_item_count: usize,
    token_usage: String,
    metadata: String,
    workspace_binding: String,
}

/// Where one write spent its time, logged on drop when any phase reaches
/// [`SLOW_WRITE_THRESHOLD`]: preparing rows before `BEGIN IMMEDIATE`, waiting
/// for it, running statements, then `COMMIT`. `hold` is statements plus
/// commit, the time inside the transaction. `COMMIT` can also run a
/// checkpoint after releasing the writer lock (see [`checkpointer`]), so
/// `hold` bounds lock ownership from above rather than proving it.
pub(crate) struct WriteTiming {
    operation: &'static str,
    session_id: Option<SessionId>,
    prepared: Instant,
    started: Instant,
    acquired: Option<Instant>,
    committing: Option<Instant>,
    rows: usize,
    bytes: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct WritePhases {
    prepare: Duration,
    wait: Duration,
    statements: Duration,
    commit: Duration,
}

impl WritePhases {
    fn hold(&self) -> Duration {
        self.statements + self.commit
    }

    fn slowest(&self) -> Duration {
        self.prepare.max(self.wait).max(self.hold())
    }
}

impl WriteTiming {
    pub(crate) fn start(operation: &'static str, session_id: Option<SessionId>) -> Self {
        let now = Instant::now();
        Self {
            operation,
            session_id,
            prepared: now,
            started: now,
            acquired: None,
            committing: None,
            rows: 0,
            bytes: 0,
        }
    }

    /// Ends preparation: everything since [`Self::start`] ran before `BEGIN`.
    pub(crate) fn begin(&mut self) {
        self.started = Instant::now();
    }

    pub(crate) fn acquired(&mut self) {
        self.acquired = Some(Instant::now());
        self.committing = None;
    }

    pub(crate) fn committing(&mut self) {
        self.committing = Some(Instant::now());
    }

    pub(crate) fn count(&mut self, rows: usize, bytes: usize) {
        self.rows = rows;
        self.bytes = bytes;
    }

    fn phases(&self, finished: Instant) -> WritePhases {
        let acquired = self.acquired.unwrap_or(finished);
        let committing = self.committing.unwrap_or(finished).max(acquired);
        WritePhases {
            prepare: self.started.duration_since(self.prepared),
            wait: acquired.duration_since(self.started),
            statements: committing.duration_since(acquired),
            commit: finished.duration_since(committing),
        }
    }
}

thread_local! {
    /// Time this thread spent in `COMMIT` and WAL checkpoints since
    /// [`take_sync_time`] last read it.
    static SYNC_TIME: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Takes the time this thread has spent in session database commits and WAL
/// checkpoints since the last call. Under `synchronous=FULL` both wait on
/// fsync, so a writer reads it to tell how much of a slow pass was the disk.
pub fn take_sync_time() -> Duration {
    SYNC_TIME.replace(Duration::ZERO)
}

fn add_sync_time(elapsed: Duration) {
    SYNC_TIME.set(SYNC_TIME.get() + elapsed);
}

impl Drop for WriteTiming {
    fn drop(&mut self) {
        let phases = self.phases(Instant::now());
        add_sync_time(phases.commit);
        if phases.slowest() < SLOW_WRITE_THRESHOLD {
            return;
        }
        warn!(
            operation = self.operation,
            session_id = self.session_id.as_ref().map(field::display),
            prepare_ms = phases.prepare.as_millis(),
            wait_ms = phases.wait.as_millis(),
            hold_ms = phases.hold().as_millis(),
            statements_ms = phases.statements.as_millis(),
            commit_ms = phases.commit.as_millis(),
            rows = self.rows,
            bytes = self.bytes,
            acquired = self.acquired.is_some(),
            pid = std::process::id(),
            "slow session database write"
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOpenEvent {
    Waiting {
        operation: &'static str,
        waited: Duration,
        budget: Duration,
    },
    Recovered,
    Finished,
}

pub struct SessionOpenRetry<'a> {
    id: SessionId,
    progress: &'a dyn Fn(SessionOpenEvent),
    cancelled: &'a dyn Fn() -> bool,
    waited: Cell<Duration>,
    attempts: Cell<usize>,
}

impl<'a> SessionOpenRetry<'a> {
    pub fn new(
        id: SessionId,
        progress: &'a dyn Fn(SessionOpenEvent),
        cancelled: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            id,
            progress,
            cancelled,
            waited: Cell::new(Duration::ZERO),
            attempts: Cell::new(0),
        }
    }

    fn check(&self, operation: &'static str) -> Result<(), SessionError> {
        if (self.cancelled)() {
            return Err(SessionError::SessionOpenCancelled { operation });
        }
        Ok(())
    }

    pub fn run<T>(
        &self,
        operation: &'static str,
        attempt: impl FnMut() -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        self.run_with_clock(operation, attempt, Instant::now, thread::sleep)
    }

    fn run_with_clock<T>(
        &self,
        operation: &'static str,
        mut attempt: impl FnMut() -> Result<T, SessionError>,
        now: impl Fn() -> Instant,
        wait: impl Fn(Duration),
    ) -> Result<T, SessionError> {
        let mut backoff = RUNTIME_INITIAL_BACKOFF;
        let mut next_progress = Duration::ZERO;
        let mut contended = false;
        loop {
            self.check(operation)?;
            match attempt() {
                Ok(value) => {
                    if contended {
                        tracing::info!(
                            session_id = %self.id,
                            operation,
                            attempts = self.attempts.get(),
                            waited_ms = self.waited.get().as_millis(),
                            "session database contention recovered"
                        );
                        (self.progress)(SessionOpenEvent::Recovered);
                    }
                    return Ok(value);
                }
                Err(SessionError::Sqlite(source)) if sqlite_busy(&source) => {
                    let started = now();
                    let attempts = self.attempts.get() + 1;
                    self.attempts.set(attempts);
                    let waited = self.waited.get();
                    let remaining = RUNTIME_CONTENTION_BUDGET.saturating_sub(waited);
                    let extended_code = source.sqlite_error().map(|error| error.extended_code);
                    if remaining <= backoff {
                        warn!(
                            session_id = %self.id,
                            operation,
                            attempts,
                            waited_ms = waited.as_millis(),
                            primary_code = ffi::SQLITE_BUSY,
                            extended_code,
                            "session database remained busy"
                        );
                        return Err(SessionError::SessionOpenContention {
                            operation,
                            attempts,
                            waited,
                            source,
                        });
                    }
                    if !contended || waited >= next_progress {
                        tracing::debug!(
                            session_id = %self.id,
                            operation,
                            attempts,
                            waited_ms = waited.as_millis(),
                            primary_code = ffi::SQLITE_BUSY,
                            extended_code,
                            "waiting for session database"
                        );
                        (self.progress)(SessionOpenEvent::Waiting {
                            operation,
                            waited,
                            budget: RUNTIME_CONTENTION_BUDGET,
                        });
                        next_progress = waited + SESSION_OPEN_PROGRESS_INTERVAL;
                    }
                    contended = true;
                    self.check(operation)?;
                    let reporting = now().saturating_duration_since(started);
                    wait(backoff.min(remaining.saturating_sub(reporting)));
                    self.waited
                        .set(waited + now().saturating_duration_since(started));
                    backoff = (backoff * 2).min(RUNTIME_MAX_BACKOFF);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

fn sqlite_busy(error: &SqliteError) -> bool {
    matches!(error.sqlite_error_code(), Some(ErrorCode::DatabaseBusy))
}

enum ConnectionRetry<'a> {
    Ordinary,
    Runtime(&'a RuntimeRetry<'a>),
    Session(&'a SessionOpenRetry<'a>),
}

impl ConnectionRetry<'_> {
    fn run<T>(
        &self,
        mut attempt: impl FnMut() -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        match self {
            Self::Ordinary => attempt(),
            Self::Runtime(retry) => retry.run(RUNTIME_CONNECTION_SETUP, attempt),
            Self::Session(retry) => retry.run(SESSION_OPEN_CONNECTION, attempt),
        }
    }
}

pub struct RuntimeRetry<'a> {
    started: Instant,
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
    retries: Cell<usize>,
}

impl<'a> RuntimeRetry<'a> {
    pub fn new(deadline: Option<Instant>, cancelled: &'a dyn Fn() -> bool) -> Self {
        let started = Instant::now();
        Self {
            started,
            deadline: deadline.map_or(started + RUNTIME_CONTENTION_BUDGET, |deadline| {
                deadline.min(started + RUNTIME_CONTENTION_BUDGET)
            }),
            cancelled,
            retries: Cell::new(0),
        }
    }

    pub(crate) fn check(&self, operation: &'static str) -> Result<(), SessionError> {
        self.check_at(operation, Instant::now())
    }

    fn check_at(&self, operation: &'static str, now: Instant) -> Result<(), SessionError> {
        if (self.cancelled)() {
            return Err(SessionError::RuntimeCancelled { operation });
        }
        if now >= self.deadline {
            return Err(SessionError::RuntimeDeadline { operation });
        }
        Ok(())
    }

    pub(crate) fn run<T>(
        &self,
        operation: &'static str,
        attempt: impl FnMut() -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        self.run_with_clock(operation, attempt, Instant::now, thread::sleep)
    }

    fn run_with_clock<T>(
        &self,
        operation: &'static str,
        mut attempt: impl FnMut() -> Result<T, SessionError>,
        now: impl Fn() -> Instant,
        wait: impl Fn(Duration),
    ) -> Result<T, SessionError> {
        let mut backoff = RUNTIME_INITIAL_BACKOFF;
        loop {
            self.check_at(operation, now())?;
            match attempt() {
                Ok(value) => return Ok(value),
                Err(SessionError::Sqlite(source)) if sqlite_busy(&source) => {
                    let attempts = self.retries.get() + 1;
                    self.retries.set(attempts);
                    let current = now();
                    if (self.cancelled)() {
                        return Err(SessionError::RuntimeCancelled { operation });
                    }
                    let remaining = self.deadline.saturating_duration_since(current);
                    let extended_code = source.sqlite_error().map(|error| error.extended_code);
                    let elapsed = current.saturating_duration_since(self.started);
                    if remaining <= backoff {
                        warn!(
                            operation,
                            attempts,
                            elapsed_ms = elapsed.as_millis(),
                            primary_code = ffi::SQLITE_BUSY,
                            extended_code,
                            "runtime SQLite contention exhausted"
                        );
                        return Err(SessionError::RuntimeContention {
                            operation,
                            attempts,
                            elapsed,
                            source,
                        });
                    }
                    tracing::debug!(
                        operation,
                        attempts,
                        elapsed_ms = elapsed.as_millis(),
                        primary_code = ffi::SQLITE_BUSY,
                        extended_code,
                        "retrying runtime SQLite contention"
                    );
                    wait(backoff);
                    backoff = (backoff * 2).min(RUNTIME_MAX_BACKOFF);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl SessionDatabase {
    pub fn open(state_dir: &StateDir) -> Result<Self, SessionError> {
        let mut database = Self::open_state(state_dir)?;
        database.open_maintenance(false)?;
        Ok(database)
    }

    pub fn open_for_session(
        state_dir: &StateDir,
        retry: &SessionOpenRetry<'_>,
    ) -> Result<Self, SessionError> {
        retry.check(SESSION_OPEN_CONNECTION)?;
        let migration_lock = shared_state_lock(
            &state_dir.path().join(SESSIONS_DB_LOCK_FILE),
            OWNER_FILE_MODE,
        )?;
        let connection = open_writable_connection(
            state_dir,
            &migration_lock,
            ConnectionRetry::Session(retry),
            true,
        )?;
        let mut database = Self {
            connection,
            state_dir: state_dir.clone(),
            change_stores: registered_change_stores(),
            _migration_lock: migration_lock,
        };
        database.open_maintenance(true)?;
        Ok(database)
    }

    fn open_maintenance(&mut self, defer_busy: bool) -> Result<(), SessionError> {
        match self.process_cleanup_jobs() {
            Err(SessionError::Sqlite(source)) if defer_busy && sqlite_busy(&source) => {
                warn!(%source, "session cleanup deferred while database is busy");
            }
            result => {
                result?;
            }
        }
        let state_dir = &self.state_dir;
        if let Err(error) = fresh_database::remove_abandoned_builds(state_dir.path()) {
            warn!(%error, "abandoned database build removal deferred");
        }
        if let Err(error) = crate::tool_outputs::retire_legacy_outputs(state_dir) {
            warn!(%error, "legacy tool output removal deferred");
        }
        // Recovery archives are bounded auxiliary exports. Unsafe or damaged
        // archive paths must never be followed, but they also must not make the
        // canonical database unavailable.
        if let Err(error) = self.reconcile_pending_archives() {
            warn!(%error, "session archive reconciliation deferred");
        }
        Ok(())
    }

    /// Opens the repository for `state` table work only. Skips artifact
    /// cleanup and archive reconciliation so a preference read never does
    /// filesystem maintenance on the caller's thread.
    pub fn open_state(state_dir: &StateDir) -> Result<Self, SessionError> {
        Self::open_state_inner(state_dir, None)
    }

    /// [`Self::open_state`] without creating the database; `None` when there is none.
    pub fn open_existing_state(state_dir: &StateDir) -> Result<Option<Self>, SessionError> {
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(StorageError::from(error).into()),
        }
        let migration_lock = shared_state_lock(
            &state_dir.path().join(SESSIONS_DB_LOCK_FILE),
            OWNER_FILE_MODE,
        )?;
        let connection =
            open_writable_connection(state_dir, &migration_lock, ConnectionRetry::Ordinary, false)?;
        Ok(Some(Self {
            connection,
            state_dir: state_dir.clone(),
            change_stores: registered_change_stores(),
            _migration_lock: migration_lock,
        }))
    }

    /// [`Self::open_existing_state`], and `None` while a Caudra that knows no
    /// spaces still uses the database.
    pub fn open_with_spaces(state_dir: &StateDir) -> Result<Option<Self>, SessionError> {
        match Self::open_existing_state(state_dir) {
            Err(SessionError::MigrationBlocked { found, .. }) if found < SPACES_VERSION => Ok(None),
            opened => opened,
        }
    }

    pub fn open_runtime(
        state_dir: &StateDir,
        retry: &RuntimeRetry<'_>,
    ) -> Result<Self, SessionError> {
        retry.check(RUNTIME_CONNECTION_SETUP)?;
        Self::open_state_inner(state_dir, Some(retry))
    }

    pub(crate) fn runtime_transaction<T>(
        &self,
        retry: &RuntimeRetry<'_>,
        operation: &'static str,
        session_id: Option<SessionId>,
        mut write: impl FnMut(&Transaction<'_>) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        self.connection.busy_timeout(Duration::ZERO)?;
        let mut timing = WriteTiming::start(operation, session_id);
        retry.run(operation, || {
            self.immediate_attempt(operation, &mut timing, &mut write, || {
                retry.check(operation)
            })
        })
    }

    /// An IMMEDIATE transaction for a bulk rewrite someone asked for, such
    /// as a usage merge. Unlike [`Self::runtime_transaction`], only the time
    /// spent waiting for another writer counts against the contention
    /// budget, so a rewrite that works longer than the budget still commits.
    pub(crate) fn maintenance_transaction<T>(
        &self,
        operation: &'static str,
        write: impl FnMut(&Transaction<'_>) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        self.maintenance_transaction_waiting(operation, write, thread::sleep)
    }

    fn maintenance_transaction_waiting<T>(
        &self,
        operation: &'static str,
        mut write: impl FnMut(&Transaction<'_>) -> Result<T, SessionError>,
        wait: impl Fn(Duration),
    ) -> Result<T, SessionError> {
        self.connection.busy_timeout(Duration::ZERO)?;
        let mut timing = WriteTiming::start(operation, None);
        let mut backoff = RUNTIME_INITIAL_BACKOFF;
        let mut waited = Duration::ZERO;
        let mut attempts = 0;
        loop {
            match self.immediate_attempt(operation, &mut timing, &mut write, || Ok(())) {
                Err(SessionError::Sqlite(source)) if sqlite_busy(&source) => {
                    attempts += 1;
                    if waited + backoff > RUNTIME_CONTENTION_BUDGET {
                        warn!(
                            operation,
                            attempts,
                            waited_ms = waited.as_millis(),
                            "maintenance SQLite contention exhausted"
                        );
                        return Err(SessionError::RuntimeContention {
                            operation,
                            attempts,
                            elapsed: waited,
                            source,
                        });
                    }
                    wait(backoff);
                    waited += backoff;
                    backoff = (backoff * 2).min(RUNTIME_MAX_BACKOFF);
                }
                result => return result,
            }
        }
    }

    fn immediate_attempt<T>(
        &self,
        operation: &'static str,
        timing: &mut WriteTiming,
        write: &mut impl FnMut(&Transaction<'_>) -> Result<T, SessionError>,
        before_commit: impl Fn() -> Result<(), SessionError>,
    ) -> Result<T, SessionError> {
        let transaction =
            Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        timing.acquired();
        let result = (|| {
            let value = write(&transaction)?;
            before_commit()?;
            timing.committing();
            transaction.commit()?;
            Ok(value)
        })();
        if result.is_err() && !self.connection.is_autocommit() {
            self.connection
                .execute_batch("ROLLBACK")
                .map_err(|source| SessionError::RuntimeRollback { operation, source })?;
        }
        result
    }

    fn open_state_inner(
        state_dir: &StateDir,
        retry: Option<&RuntimeRetry<'_>>,
    ) -> Result<Self, SessionError> {
        let lock_path = state_dir.path().join(SESSIONS_DB_LOCK_FILE);
        let migration_lock = if retry.is_some() {
            fs::create_dir_all(state_dir.path()).map_err(StorageError::from)?;
            ensure_real_directory(state_dir.path(), false).map_err(StorageError::from)?;
            create_owner_only(&lock_path)?;
            let file = existing_state_lock(&lock_path)?;
            file.try_lock_shared()
                .map_err(io::Error::from)
                .map_err(StorageError::from)?;
            file
        } else {
            shared_state_lock(&lock_path, OWNER_FILE_MODE)?
        };
        let connection = open_writable_connection(
            state_dir,
            &migration_lock,
            retry.map_or(ConnectionRetry::Ordinary, ConnectionRetry::Runtime),
            true,
        )?;
        Ok(Self {
            connection,
            state_dir: state_dir.clone(),
            change_stores: registered_change_stores(),
            _migration_lock: migration_lock,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.state_dir.path().join(SESSIONS_DB_FILE)
    }

    pub(crate) fn open_permission_admin(state_dir: &StateDir) -> Result<Self, SessionError> {
        let migration_lock =
            try_exclusive_existing_state_lock(&state_dir.path().join(SESSIONS_DB_LOCK_FILE))?
                .ok_or_else(|| {
                    StorageError::Io(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "stop all sessions and close storage readers before rebinding permissions",
                    ))
                })?;
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        let file = open_owner_only_existing(&path)?;
        validate_existing_database_sidecars(&path)?;
        let connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        configure_wal_retention(&connection, true)?;
        let current = open_owner_only_existing(&path)?;
        validate_existing_database_sidecars(&path)?;
        #[cfg(unix)]
        if file.metadata().map_err(StorageError::from)?.ino()
            != current.metadata().map_err(StorageError::from)?.ino()
            || file.metadata().map_err(StorageError::from)?.dev()
                != current.metadata().map_err(StorageError::from)?.dev()
        {
            return Err(StorageError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "permission database identity changed while opening",
            ))
            .into());
        }
        #[cfg(not(unix))]
        let _ = (&file, &current);
        connection.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_SQLITE_VALUE_BYTES)?;
        verify_current_schema(&connection)?;
        connection.execute_batch("PRAGMA trusted_schema = OFF;")?;
        Ok(Self {
            connection,
            state_dir: state_dir.clone(),
            change_stores: registered_change_stores(),
            _migration_lock: migration_lock,
        })
    }

    /// Would this binary need the exclusive migration lock on open? A missing
    /// database needs no migration. An incompatible version is an error.
    pub fn migration_required(state_dir: &StateDir) -> Result<bool, SessionError> {
        let database = match Self::open_for_inspection(state_dir, Some(Duration::ZERO), true) {
            Err(SessionError::Storage(StorageError::NotFound(_))) => return Ok(false),
            result => result?,
        };
        let snapshot = database.connection.unchecked_transaction()?;
        let version = snapshot.pragma_query_value(None, "user_version", |row| row.get(0))?;
        reject_unmigratable(version)?;
        if version == 0 {
            verify_empty_database(&snapshot)?;
        } else {
            verify_application_id(&snapshot)?;
        }
        requires_cutover(&snapshot, version)
    }

    pub fn open_read_only(state_dir: &StateDir) -> Result<Self, SessionError> {
        Self::open_read_only_inner(state_dir, None, true)
    }

    /// Background inspection must not wait on a migration or SQLite writer.
    pub fn open_read_only_nonblocking(state_dir: &StateDir) -> Result<Self, SessionError> {
        Self::open_read_only_inner(state_dir, Some(Duration::ZERO), true)
    }

    /// Like [`Self::open_read_only_nonblocking`], but waits up to `wait` for a
    /// SQLite writer, never for a migration.
    pub fn open_read_only_briefly(
        state_dir: &StateDir,
        wait: Duration,
    ) -> Result<Self, SessionError> {
        Self::open_read_only_inner(state_dir, Some(wait), true)
    }

    /// Like [`Self::open_read_only_briefly`], for a connection kept across
    /// reads. It refuses a database closed without its WAL, which only an
    /// immutable snapshot under an exclusive lock reads, so the connection
    /// never locks writers out and [`Self::data_version`] moves with each
    /// commit.
    pub fn open_read_only_shared(
        state_dir: &StateDir,
        wait: Duration,
    ) -> Result<Self, SessionError> {
        Self::open_read_only_inner(state_dir, Some(wait), false)
    }

    fn open_read_only_inner(
        state_dir: &StateDir,
        writer_wait: Option<Duration>,
        snapshot: bool,
    ) -> Result<Self, SessionError> {
        let database = Self::open_for_inspection(state_dir, writer_wait, snapshot)?;
        verify_current_schema(&database.connection)?;
        Ok(database)
    }

    /// `writer_wait` is how long to wait for a SQLite writer without waiting
    /// for a migration; `None` waits for both as an ordinary open does.
    /// Without `snapshot`, a database closed without its WAL, which only an
    /// immutable snapshot reads, is refused.
    fn open_for_inspection(
        state_dir: &StateDir,
        writer_wait: Option<Duration>,
        snapshot: bool,
    ) -> Result<Self, SessionError> {
        let path = absolute(state_dir.path().join(SESSIONS_DB_FILE)).map_err(StorageError::from)?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(StorageError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "session database path {} is not a regular file",
                        path.display()
                    ),
                ))
                .into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StorageError::NotFound(path.display().to_string()).into());
            }
            Err(error) => return Err(StorageError::from(error).into()),
        }
        // Inspection must not create files, change journal mode, or initialize
        // a schema. Normal writable initialization creates this lock file.
        let unavailable = || {
            StorageError::Io(io::Error::new(
                io::ErrorKind::WouldBlock,
                READ_ONLY_DATABASE_UNAVAILABLE,
            ))
        };
        let offline = match database_sidecars_exist(&path)? {
            [true, true, _] => false,
            [false, false, false] if snapshot => true,
            _ => return Err(unavailable().into()),
        };
        let lock_path = path.with_file_name(SESSIONS_DB_LOCK_FILE);
        let migration_lock = if offline {
            try_exclusive_existing_state_lock(&lock_path)?.ok_or_else(unavailable)?
        } else if writer_wait.is_some() {
            let file = existing_state_lock(&lock_path)?;
            file.try_lock_shared()
                .map_err(io::Error::from)
                .map_err(StorageError::from)?;
            file
        } else {
            shared_existing_state_lock(&lock_path)?
        };
        match database_sidecars_exist(&path)? {
            [true, true, _] if !offline => {}
            [false, false, false] if offline => {}
            _ => return Err(unavailable().into()),
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let connection = if offline {
            Connection::open_with_flags(
                immutable_database_uri(&path)?,
                flags | OpenFlags::SQLITE_OPEN_URI,
            )?
        } else {
            Connection::open_with_flags(&path, flags)?
        };
        connection.busy_timeout(writer_wait.unwrap_or(BUSY_TIMEOUT))?;
        connection.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_SQLITE_VALUE_BYTES)?;
        connection.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")?;
        Ok(Self {
            connection,
            state_dir: state_dir.clone(),
            change_stores: registered_change_stores(),
            _migration_lock: migration_lock,
        })
    }

    pub fn raw_permission_snapshot(&self) -> Result<RawPermissionSnapshot, SessionError> {
        let transaction = self.connection.unchecked_transaction()?;
        let snapshot = raw_permission_snapshot_on(&transaction)?;
        transaction.commit()?;
        Ok(snapshot)
    }

    pub fn visit_permission_history(
        &self,
        max_rows: usize,
        max_bytes: usize,
        max_row_bytes: usize,
        mut visit: impl FnMut(&str, &str),
    ) -> Result<PermissionHistoryScan, SessionError> {
        let transaction = self.connection.unchecked_transaction()?;
        let mut report = PermissionHistoryScan::default();
        for table in ["main_history_items", "subagent_history_items"] {
            let mut statement = transaction.prepare(&format!(
                "SELECT s.cwd, h.byte_count, CASE WHEN h.byte_count <= ?1 THEN h.payload END FROM {table} h JOIN sessions s ON s.id = h.session_id ORDER BY h.session_id, {}h.ordinal",
                if table == "subagent_history_items" { "h.subagent_id, " } else { "" }
            ))?;
            let mut rows = statement.query([to_i64(max_row_bytes, "history row limit")?])?;
            while let Some(row) = rows.next()? {
                let bytes = from_i64_usize(row.get(1)?, "history payload bytes")?;
                if report.rows >= max_rows || bytes > max_bytes.saturating_sub(report.bytes) {
                    report.truncated = true;
                    break;
                }
                report.rows += 1;
                report.bytes += bytes;
                if bytes > max_row_bytes {
                    report.oversized_rows += 1;
                    continue;
                }
                let cwd: String = row.get(0)?;
                let payload = payload_from_row(row, 2, "history payload")?;
                visit(&cwd, &payload);
            }
            if report.truncated {
                break;
            }
        }
        transaction.commit()?;
        Ok(report)
    }

    /// Samples current local project history without loading sessions or outputs.
    /// Indexed session/stream scans keep empty sessions, duplicate rows and skipped
    /// payloads inside the same budgets. `report` survives a partial read failure.
    pub fn visit_history_records(
        &self,
        project: &str,
        limits: &HistoryReadLimits,
        report: &mut HistoryReadReport,
        should_stop: impl Fn() -> bool,
        visit: impl FnMut(HistoryRecord<'_>) -> ControlFlow<()>,
    ) -> Result<(), SessionError> {
        self.visit_history_records_with_session_limit(
            project,
            limits,
            None,
            report,
            should_stop,
            visit,
        )
    }

    pub fn visit_history_records_with_session_limit(
        &self,
        project: &str,
        limits: &HistoryReadLimits,
        max_rows_per_session: Option<usize>,
        report: &mut HistoryReadReport,
        should_stop: impl Fn() -> bool,
        mut visit: impl FnMut(HistoryRecord<'_>) -> ControlFlow<()>,
    ) -> Result<(), SessionError> {
        report.max_rows_per_session = max_rows_per_session;
        let max_rows_per_session = max_rows_per_session.unwrap_or(usize::MAX);
        let transaction = self.connection.unchecked_transaction()?;
        let mut sessions = transaction.prepare(
            "SELECT id FROM sessions INDEXED BY sessions_cwd_updated \
             WHERE cwd = ?1 ORDER BY updated_at DESC, id DESC LIMIT ?2",
        )?;
        let mut session_rows = sessions.query(params![
            project,
            to_i64(
                limits.max_sessions.saturating_add(1),
                "history session limit"
            )?,
        ])?;
        'sessions: loop {
            if should_stop() {
                report.stopped = true;
                break;
            }
            let Some(session) = session_rows.next()? else {
                break;
            };
            if report.sessions >= limits.max_sessions {
                report.truncated = true;
                break;
            }
            report.sessions += 1;
            let session_id = id_from_row(session, 0)?;
            if session_id.created_ms().is_none() {
                report.invalid_records += 1;
                continue;
            }
            let session_index = report.per_session.len();
            report.per_session.push(HistorySessionReadReport {
                session_id,
                rows: 0,
                bytes: 0,
                row_cutoff: false,
            });
            let session_report = &mut report.per_session[session_index];
            for (table, stream, order) in [
                ("main_history_items", "NULL", "ordinal DESC"),
                (
                    "subagent_history_items",
                    "subagent_id",
                    "subagent_id DESC, ordinal DESC",
                ),
            ] {
                if should_stop() {
                    report.stopped = true;
                    break 'sessions;
                }
                let mut statement = transaction.prepare(&format!(
                    "SELECT CASE WHEN length(CAST({stream} AS BLOB)) <= {MAX_IDENTIFIER_BYTES} THEN {stream} END, \
                     ordinal, byte_count, \
                     CASE WHEN byte_count <= ?2 THEN payload END \
                     FROM {table} WHERE session_id = ?1 ORDER BY {order} LIMIT ?3"
                ))?;
                let mut rows = statement.query(params![
                    session_id.as_bytes().as_slice(),
                    to_i64(
                        limits.max_row_bytes.min(limits.max_bytes),
                        "history row limit"
                    )?,
                    to_i64(
                        limits
                            .max_rows
                            .saturating_sub(report.rows)
                            .min(max_rows_per_session.saturating_sub(session_report.rows))
                            .saturating_add(1),
                        "history row count"
                    )?,
                ])?;
                loop {
                    if should_stop() {
                        report.stopped = true;
                        break 'sessions;
                    }
                    let Some(row) = rows.next()? else { break };
                    if session_report.rows >= max_rows_per_session {
                        session_report.row_cutoff = true;
                        report.session_row_cutoffs += 1;
                        report.truncated = true;
                        continue 'sessions;
                    }
                    let bytes = from_i64_usize(row.get(2)?, "history payload bytes")?;
                    if report.rows >= limits.max_rows
                        || bytes > limits.max_bytes.saturating_sub(report.bytes)
                    {
                        report.truncated = true;
                        break 'sessions;
                    }
                    report.rows += 1;
                    report.bytes += bytes;
                    session_report.rows += 1;
                    session_report.bytes += bytes;
                    if bytes > limits.max_row_bytes {
                        report.oversized_rows += 1;
                        continue;
                    }
                    let text = payload_from_row(row, 3, "history payload")?;
                    let Ok(payload) = serde_json::from_str::<Value>(&text) else {
                        report.invalid_records += 1;
                        continue;
                    };
                    let Some((history_id, timestamp_ms)) = history_record_identity(&payload) else {
                        report.invalid_records += 1;
                        continue;
                    };
                    let subagent_id: Option<String> = row.get(0)?;
                    if table == "subagent_history_items" && subagent_id.is_none() {
                        report.invalid_records += 1;
                        continue;
                    }
                    let ordinal = from_i64(row.get(1)?, "history ordinal")?;
                    if visit(HistoryRecord {
                        session_id,
                        current_cwd: project,
                        subagent_id: subagent_id.as_deref(),
                        ordinal,
                        history_id,
                        timestamp_ms,
                        payload: &payload,
                    })
                    .is_break()
                    {
                        report.stopped = true;
                        break 'sessions;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn repair_permission_reviews(
        state_dir: &StateDir,
        expected: &RawPermissionSnapshot,
        replacement: &RawPermissionSnapshot,
    ) -> Result<PathBuf, SessionError> {
        validate_permission_replacement(expected, replacement)?;
        let mut database = Self::open_permission_admin(state_dir)?;
        if database.raw_permission_snapshot()? != *expected {
            return Err(invalid_permission_repair());
        }
        let backup_path = permission_review_backup(state_dir)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options
            .mode(OWNER_FILE_MODE)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        let backup_file = options.open(&backup_path).map_err(StorageError::from)?;
        let mut destination = Connection::open_with_flags(
            &backup_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        Backup::new(&database.connection, &mut destination)?.run_to_completion(
            BACKUP_PAGES_PER_STEP,
            Duration::ZERO,
            None,
        )?;
        quick_check_on(&destination)?;
        destination.close().map_err(|(_, error)| error)?;
        backup_file.sync_all().map_err(StorageError::from)?;
        sync_parent_dir_durable(&backup_path)?;
        let transaction = database
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if raw_permission_snapshot_on(&transaction)? != *expected {
            return Err(invalid_permission_repair());
        }
        if expected.persistent != replacement.persistent {
            let changed = transaction.execute(
                "UPDATE state SET value = ?1 WHERE scope = ?2 AND key = ?3 AND value = ?4",
                params![
                    replacement.persistent,
                    STATE_SCOPE_GLOBAL,
                    PERMISSION_RULES_KEY,
                    expected.persistent
                ],
            )?;
            if changed != 1 {
                return Err(invalid_permission_repair());
            }
        }
        for (before, after) in expected.sessions.iter().zip(&replacement.sessions) {
            if before.metadata == after.metadata {
                continue;
            }
            let delta = to_i64(after.metadata.len(), "metadata bytes")?
                - to_i64(before.metadata.len(), "metadata bytes")?;
            let changed = transaction.execute(
                "UPDATE sessions SET metadata = ?1, logical_bytes = logical_bytes + ?2, write_version = write_version + 1 WHERE id = ?3 AND write_version = ?4 AND metadata = ?5 AND logical_bytes + ?2 >= 0",
                params![after.metadata, delta, before.id.as_bytes().as_slice(), before.write_version, before.metadata],
            )?;
            if changed != 1 {
                return Err(invalid_permission_repair());
            }
        }
        transaction.commit()?;
        Ok(backup_path)
    }

    pub fn file_bytes(&self) -> SessionFileBytes {
        let path = self.path();
        SessionFileBytes {
            database: file_len(&path),
            wal: file_len(&database_sidecar(&path, WAL_SUFFIX)),
            shm: file_len(&database_sidecar(&path, SHM_SUFFIX)),
        }
    }

    pub fn stats(&self) -> Result<SessionStorageStats, SessionError> {
        let files = self.file_bytes();
        let page_size = pragma_u64(&self.connection, "page_size")?;
        let page_count = pragma_u64(&self.connection, "page_count")?;
        let freelist_count = pragma_u64(&self.connection, "freelist_count")?;
        let auto_vacuum: i64 = self
            .connection
            .pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
        let schema_version: i64 =
            self.connection
                .pragma_query_value(None, "user_version", |row| row.get(0))?;
        let (
            session_count,
            pinned_count,
            trimmed_count,
            history_item_count,
            tool_output_count,
            subagent_item_count,
            logical_bytes,
        ) = self.connection.query_row(
            "SELECT count(*), coalesce(sum(pinned), 0),\
                    coalesce(sum(trimmed_at IS NOT NULL AND trimmed_at >= updated_at), 0),\
                    coalesce(sum(history_item_count), 0),\
                    coalesce(sum(tool_output_count), 0),\
                    coalesce(sum(subagent_item_count), 0),\
                    coalesce(sum(logical_bytes), 0) FROM sessions",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            },
        )?;
        let pending_cleanup_jobs: i64 =
            self.connection
                .query_row("SELECT count(*) FROM cleanup_jobs", [], |row| row.get(0))?;
        let hooks = hook_totals(&self.connection)?;
        let (background_invocation_count, background_bytes) = self.connection.query_row(
            "SELECT count(*), coalesce(sum(bytes), 0) + (SELECT coalesce(sum(length(event_id)), 0) FROM background_receipts) + (SELECT coalesce(sum(byte_count + length(CAST(invocation_id AS BLOB)) + length(CAST(task_id AS BLOB))), 0) FROM job_owner_checkpoints) + (SELECT coalesce(sum(byte_count), 0) FROM background_transcripts) FROM background_tasks",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        let (saved_output_count, saved_output_bytes) = self.connection.query_row(
            "SELECT count(*), coalesce(sum(byte_count), 0) FROM saved_tool_outputs",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        let state_path = self.state_dir.path();
        let media = MediaStore::new(&self.state_dir).usage();
        Ok(SessionStorageStats {
            database_bytes: files.database,
            wal_bytes: files.wal,
            shm_bytes: files.shm,
            page_size,
            page_count,
            freelist_count,
            auto_vacuum,
            schema_version,
            session_count: from_i64(session_count, "session count")?,
            pinned_count: from_i64(pinned_count, "pinned count")?,
            trimmed_count: from_i64(trimmed_count, "trimmed count")?,
            history_item_count: from_i64(history_item_count, "history item count")?,
            tool_output_count: from_i64(tool_output_count, "tool output count")?,
            subagent_item_count: from_i64(subagent_item_count, "subagent item count")?,
            logical_bytes: from_i64(logical_bytes, "logical bytes")?,
            hook_firing_count: hooks.firing_count,
            hook_action_count: hooks.action_count,
            hook_bytes: hooks.bytes,
            background_invocation_count: from_i64(
                background_invocation_count,
                "background invocation count",
            )?,
            background_bytes: from_i64(background_bytes, "background bytes")?,
            saved_output_count: from_i64(saved_output_count, "saved output count")?,
            saved_output_bytes: from_i64(saved_output_bytes, "saved output bytes")?,
            snapshot_bytes: directory_bytes(&state_path.join(WORKSPACE_CHANGES_DIR)),
            archive_bytes: directory_bytes(
                &state_path
                    .join(super::SESSIONS_DIR)
                    .join(super::ARCHIVE_DIR),
            ),
            media_files: media.files as u64,
            media_bytes: media.bytes,
            pending_cleanup_jobs: from_i64(pending_cleanup_jobs, "pending cleanup jobs")?,
        })
    }

    /// Records that a session was opened without touching `updated_at` or
    /// `write_version`, so list order and in-flight delta saves are unaffected.
    pub fn mark_opened(&self, id: SessionId) -> Result<(), SessionError> {
        self.connection.execute(
            "UPDATE sessions SET last_opened_at = unixepoch() WHERE id = ?1",
            params![id.as_bytes().as_slice()],
        )?;
        Ok(())
    }

    pub fn mark_opened_for_session(
        &self,
        id: SessionId,
        retry: &SessionOpenRetry<'_>,
    ) -> Result<(), SessionError> {
        self.connection.busy_timeout(Duration::ZERO)?;
        retry.run(SESSION_OPEN_MARK, || self.mark_opened(id))
    }

    /// `caudra storage pin` and `unpin`: a pin keeps the place it has.
    pub fn set_pinned(&self, id: SessionId, pinned: bool) -> Result<(), SessionError> {
        self.set_pin(id, if pinned { Pin::Pinned } else { Pin::Unpinned })
    }

    /// Writes `pinned` and `pin_order` together, so the one is set exactly
    /// while the other is.
    pub fn set_pin(&self, id: SessionId, pin: Pin) -> Result<(), SessionError> {
        let id_bytes = id.as_bytes().as_slice();
        let changed = match pin {
            Pin::Unpinned => self.connection.execute(
                "UPDATE sessions SET pinned = 0, pin_order = NULL WHERE id = ?1",
                params![id_bytes],
            )?,
            Pin::Pinned => self.connection.execute(
                "UPDATE sessions SET pinned = 1, pin_order = coalesce(pin_order, \
                 (SELECT coalesce(max(pin_order) + 1, 0) FROM sessions)) WHERE id = ?1",
                params![id_bytes],
            )?,
            Pin::At(order) => self.connection.execute(
                "UPDATE sessions SET pinned = 1, pin_order = ?2 WHERE id = ?1",
                params![id_bytes, order],
            )?,
        };
        if changed == 0 {
            return Err(StorageError::NotFound(id.to_string()).into());
        }
        Ok(())
    }

    /// Retitles the session `lease` holds as a save of the new title would,
    /// without reading its transcript. Holding the lease is what keeps any
    /// process from saving its own title back over this one.
    pub fn rename(&self, lease: &SessionLease, title: &str) -> Result<(), SessionError> {
        let id = lease.id();
        lease.validate(&self.state_dir, id)?;
        validate_len(TITLE_FIELD, title.len(), MAX_TITLE_BYTES)?;
        let changed = self.connection.execute(
            "UPDATE sessions SET title = ?2, write_version = write_version + 1 WHERE id = ?1",
            params![id.as_bytes().as_slice(), title],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(id.to_string()).into());
        }
        Ok(())
    }

    /// Archiving an archived session keeps when it was first archived.
    pub fn set_archived(&self, id: SessionId, archived: bool) -> Result<(), SessionError> {
        let changed = self.connection.execute(
            "UPDATE sessions SET archived_at = \
             CASE WHEN ?2 THEN coalesce(archived_at, unixepoch()) END WHERE id = ?1",
            params![id.as_bytes().as_slice(), archived],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(id.to_string()).into());
        }
        Ok(())
    }

    /// Every session pinned or archived. Read whole, since few ever are; any
    /// other session has the default arrangement.
    pub fn arrangements(&self) -> Result<HashMap<SessionId, SessionArrangement>, SessionError> {
        let mut statement = self.connection.prepare(
            "SELECT id, pin_order, archived_at FROM sessions \
             WHERE pin_order IS NOT NULL OR archived_at IS NOT NULL",
        )?;
        let mut rows = statement.query([])?;
        let mut arrangements = HashMap::new();
        while let Some(row) = rows.next()? {
            let archived_at = row
                .get::<_, Option<i64>>(2)?
                .map(|at| from_i64(at, "sessions.archived_at"))
                .transpose()?;
            arrangements.insert(
                id_from_row(row, 0)?,
                SessionArrangement {
                    pin_order: row.get(1)?,
                    archived_at,
                },
            );
        }
        Ok(arrangements)
    }

    /// The space of every session outside General, `None` while nobody decided it.
    pub fn sessions_outside_general(
        &self,
    ) -> Result<HashMap<SessionId, Option<SpaceId>>, SessionError> {
        let mut statement = self.connection.prepare(OUTSIDE_GENERAL_QUERY)?;
        let mut rows = statement.query([spaces::GENERAL.to_string()])?;
        let mut outside = HashMap::new();
        while let Some(row) = rows.next()? {
            let space: Option<String> = row.get(1)?;
            let space = space.map(|space| spaces::parse_space(&space)).transpose()?;
            outside.insert(id_from_row(row, 0)?, space);
        }
        Ok(outside)
    }

    /// Folds one turn into its hourly bucket. Accumulating rather than
    /// inserting keeps the table bounded by time instead of by turn count.
    pub fn record_usage(&self, entry: &LedgerEntry) -> Result<(), SessionError> {
        // RAISE(FAIL) can retain statement changes; a failed contribution must be safe to retry.
        let transaction = self.connection.unchecked_transaction()?;
        insert_usage(&transaction, entry)?;
        transaction.commit()?;
        Ok(())
    }

    /// Reattributes all recorded usage for one exact cwd, even without surviving sessions.
    pub fn relocate_project_usage(
        &mut self,
        source: &str,
        destination: &str,
    ) -> Result<ProjectUsageRelocation, SessionError> {
        validate_relocation_paths(Some(source), destination)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = relocate_project_usage_on(&transaction, source, destination)?;
        transaction.commit()?;
        Ok(result)
    }

    pub fn usage_buckets(&self, since: Option<i64>) -> Result<Vec<UsageBucket>, SessionError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT {BUCKET_COLUMNS} FROM usage_ledger WHERE bucket_start >= ?1 \
             ORDER BY bucket_start DESC, provider ASC, provider_account ASC, model ASC, cwd ASC, \
                 purpose ASC",
        ))?;
        statement
            .query_and_then([since.unwrap_or(i64::MIN)], Self::usage_bucket)?
            .collect()
    }

    /// `providers` widens the provider and account filters to the keys they
    /// list.
    pub(crate) fn usage_buckets_in(
        &self,
        query: &UsageQuery,
        providers: &ProviderKeys,
    ) -> Result<Vec<UsageBucket>, SessionError> {
        let mut statement = self.connection.prepare(&format!("SELECT {BUCKET_COLUMNS} FROM usage_ledger
             WHERE bucket_start >= :from AND bucket_start < :to AND {USAGE_FILTERS} ORDER BY bucket_start"))?;
        statement
            .query_and_then(
                usage_params!(query.filters, providers, ":from": query.from.unwrap_or(i64::MIN), ":to": query.to),
                Self::usage_bucket,
            )?
            .collect()
    }

    pub(crate) fn usage_places_in(
        &self,
        query: &UsageQuery,
        providers: &ProviderKeys,
    ) -> Result<Vec<Place>, SessionError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT DISTINCT project, worktree FROM usage_ledger \
             WHERE bucket_start >= :from AND bucket_start < :to AND {USAGE_FILTERS} \
             ORDER BY project, worktree"
        ))?;
        statement
            .query_and_then(
                usage_params!(query.filters, providers, ":from": query.from.unwrap_or(i64::MIN), ":to": query.to),
                |row| {
                    Ok(Place {
                        project: row.get(0)?,
                        worktree: row.get(1)?,
                    })
                },
            )?
            .collect()
    }

    pub(crate) fn usage_since(
        &self,
        filters: &UsageFilters,
        providers: &ProviderKeys,
    ) -> Result<Option<i64>, SessionError> {
        Ok(self.connection.query_row(
            &format!("SELECT min(bucket_start) FROM usage_ledger WHERE {USAGE_FILTERS}"),
            usage_params!(filters, providers),
            |row| row.get(0),
        )?)
    }

    /// Every endpoint key the ledger files spend under.
    pub(crate) fn ledger_endpoints(&self) -> Result<Vec<String>, SessionError> {
        ledger_endpoints(&self.connection)
    }

    fn usage_bucket(row: &Row<'_>) -> Result<UsageBucket, SessionError> {
        Ok(UsageBucket {
            bucket_start: row.get(0)?,
            provider: row.get(1)?,
            provider_account: row.get(2)?,
            model: row.get(3)?,
            cwd: row.get(4)?,
            purpose: row.get(5)?,
            ephemeral: row.get::<_, i64>(6)? != 0,
            subscription: row.get::<_, i64>(7)? != 0,
            input: from_i64(row.get(8)?, "usage_ledger.input_tokens")?,
            output: from_i64(row.get(9)?, "usage_ledger.output_tokens")?,
            cache_creation: from_i64(row.get(10)?, "usage_ledger.cache_creation")?,
            cache_read: from_i64(row.get(11)?, "usage_ledger.cache_read")?,
            cost: row.get(12)?,
            priced_turns: from_i64(row.get(13)?, "usage_ledger.priced_turns")?,
            unpriced_turns: from_i64(row.get(14)?, "usage_ledger.unpriced_turns")?,
            project: row.get(15)?,
            worktree: row.get(16)?,
        })
    }

    pub fn prune_usage_before(&self, bucket_start: i64) -> Result<usize, SessionError> {
        Ok(self.connection.execute(
            "DELETE FROM usage_ledger WHERE bucket_start < ?1",
            params![bucket_start],
        )?)
    }

    /// Costs are the two recorded payer columns, never a new price estimate. Token totals
    /// fold the owning session's model rows, which already include task turns. The TUI
    /// headline uses the separately saved `session.token_usage` and can differ on resume.
    pub fn session_usage_ranking(
        &self,
        from: Option<i64>,
        to: i64,
        project: Option<&str>,
        worktree: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionRow>, SessionError> {
        let from = from.unwrap_or(i64::MIN);
        let places = SessionPlaces::read(&self.connection)?;
        let cwds = if project.is_some() || worktree.is_some() {
            Some(self.placed_cwds(&places, from, to, project, worktree)?)
        } else {
            None
        };
        let mut statement = self.connection.prepare(
            "SELECT s.id, s.title, s.cwd, s.model, s.updated_at, sum(u.input_tokens) AS input,
                    sum(u.output_tokens) AS output, sum(u.cache_creation) AS created, sum(u.cache_read) AS cached,
                    sum(u.cost) AS billed, sum(u.subscription_cost) AS covered
             FROM sessions s JOIN model_usage u ON u.session_id = s.id
             WHERE s.updated_at >= ?1 AND s.updated_at < ?2
                 AND (?3 IS NULL OR s.cwd IN (SELECT value FROM json_each(?3)))
             GROUP BY s.id ORDER BY coalesce(billed,0) + coalesce(covered,0) DESC,
                 input + output + created + cached DESC, s.updated_at DESC, s.id LIMIT ?4"
        )?;
        statement
            .query_and_then(params![from, to, cwds, limit], |row| {
                Ok(SessionRow {
                    session: usage_identity(row, &places)?,
                    totals: SessionAmounts {
                        input: from_i64(row.get(5)?, MODEL_USAGE.fields[0])?,
                        output: from_i64(row.get(6)?, MODEL_USAGE.fields[1])?,
                        cache_creation: from_i64(row.get(7)?, MODEL_USAGE.fields[2])?,
                        cache_read: from_i64(row.get(8)?, MODEL_USAGE.fields[3])?,
                        cost: row.get(9)?,
                        subscription_cost: row.get(10)?,
                    },
                })
            })?
            .collect()
    }

    /// The directories of sessions updated in `[from, to)` that `places` puts
    /// in `project` and `worktree`, as a JSON array.
    fn placed_cwds(
        &self,
        places: &SessionPlaces,
        from: i64,
        to: i64,
        project: Option<&str>,
        worktree: Option<&str>,
    ) -> Result<String, SessionError> {
        let mut cwds = Vec::new();
        let mut statement = self.connection.prepare(
            "SELECT DISTINCT cwd FROM sessions WHERE updated_at >= ?1 AND updated_at < ?2",
        )?;
        let mut rows = statement.query(params![from, to])?;
        while let Some(row) = rows.next()? {
            let cwd: String = row.get(0)?;
            let place = places.of(&cwd);
            if project.is_none_or(|project| project == place.project)
                && worktree.is_none_or(|worktree| worktree == place.worktree)
            {
                cwds.push(cwd);
            }
        }
        Ok(Value::from(cwds).to_string())
    }

    /// Purpose rows are an alternate breakdown of the same spend, not additional usage.
    /// With a separate ephemeral session root, warming episodes live in the persistent
    /// ledger: the lifetime report includes them, but this session snapshot does not.
    pub fn session_usage(
        &self,
        id: SessionId,
    ) -> Result<Option<(SessionUsage, WarmingSummary)>, SessionError> {
        let snapshot = self.connection.unchecked_transaction()?;
        let mut stmt = snapshot
            .prepare("SELECT id, title, cwd, model, updated_at FROM sessions WHERE id = ?1")?;
        let places = SessionPlaces::read(&snapshot)?;
        let Some(session) = stmt
            .query_and_then([id.as_bytes().as_slice()], |row| {
                usage_identity(row, &places)
            })?
            .next()
            .transpose()?
        else {
            return Ok(None);
        };
        drop(stmt);
        let models = query_usage(&snapshot, &MODEL_USAGE, id)?;
        let purposes = query_usage(&snapshot, &PURPOSE_USAGE, id)?;
        let warming = self.warming_summary(Some(&id.to_string()), None, None, None, None)?;
        snapshot.commit()?;
        let mut totals = StoredTokenUsage::default();
        for usage in models.values() {
            totals += *usage;
        }
        Ok(Some((
            SessionUsage {
                session,
                totals: totals.into(),
                by_model: ranked_session_slices(models),
                by_purpose: ranked_session_slices(purposes),
            },
            warming,
        )))
    }

    /// Folds one call into its hourly bucket, the way [`Self::record_usage`]
    /// folds one turn.
    pub fn record_tool_call(&self, entry: &ToolLedgerEntry) -> Result<(), SessionError> {
        let transaction =
            Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        merge_tool_bucket(&transaction, entry)?;
        transaction.commit()?;
        Ok(())
    }

    /// Recorded calls, optionally from `since` and optionally for one exact
    /// `cwd`, which is what separates the project answer from the global one.
    pub fn tool_buckets(
        &self,
        since: Option<i64>,
        project: Option<&str>,
    ) -> Result<Vec<ToolBucket>, SessionError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT {TOOL_BUCKET_COLUMNS} FROM tool_ledger \
             WHERE (?1 IS NULL OR bucket_start >= ?1) AND (?2 IS NULL OR project = ?2) \
             ORDER BY bucket_start DESC, tool ASC, source ASC, cwd ASC, outcome ASC"
        ))?;
        let mut rows = statement.query(params![since, project])?;
        let mut buckets = Vec::new();
        while let Some(row) = rows.next()? {
            buckets.push(tool_bucket_from_row(row)?);
        }
        Ok(buckets)
    }

    pub fn prune_tool_calls_before(&self, bucket_start: i64) -> Result<usize, SessionError> {
        Ok(self.connection.execute(
            "DELETE FROM tool_ledger WHERE bucket_start < ?1",
            params![bucket_start],
        )?)
    }

    /// Scalar facts for every session, or for one working directory. Payload
    /// tables are never joined to plan retention; hook rows contribute
    /// their accounted size only.
    pub fn session_facts(&self, cwd: Option<&str>) -> Result<Vec<SessionFacts>, SessionError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT id, title, cwd, created_at, updated_at, last_opened_at, pinned, trimmed_at,\
                    logical_bytes + {SESSION_HOOK_BYTES} \
                    + {SESSION_SCRIPT_BYTES} + {SESSION_OWNER_CHECKPOINT_BYTES} + {} + {}, \
                    json_extract(metadata, '$.pending_revert') IS NOT NULL \
             FROM sessions WHERE ?1 IS NULL OR cwd = ?1 \
             ORDER BY max(updated_at, coalesce(last_opened_at, 0)) DESC, id DESC",
            crate::background::SESSION_BYTES,
            crate::shell_history::SESSION_BYTES
        ))?;
        let mut rows = statement.query(params![cwd])?;
        let mut facts = Vec::new();
        while let Some(row) = rows.next()? {
            facts.push(SessionFacts {
                id: id_from_row(row, 0)?,
                title: row.get(1)?,
                cwd: row.get(2)?,
                created_at: from_i64(row.get(3)?, "sessions.created_at")?,
                updated_at: from_i64(row.get(4)?, "sessions.updated_at")?,
                last_opened_at: row
                    .get::<_, Option<i64>>(5)?
                    .map(|value| from_i64(value, "sessions.last_opened_at"))
                    .transpose()?,
                pinned: row.get::<_, i64>(6)? != 0,
                trimmed_at: row
                    .get::<_, Option<i64>>(7)?
                    .map(|value| from_i64(value, "sessions.trimmed_at"))
                    .transpose()?,
                logical_bytes: from_i64(row.get(8)?, "sessions.logical_bytes")?,
                pending_revert: row.get::<_, i64>(9)? != 0,
            });
        }
        Ok(facts)
    }

    /// What session `id` holds uncompressed, read without loading it: the
    /// figure its next load weighs itself against.
    pub fn logical_bytes(&self, id: SessionId) -> Result<usize, SessionError> {
        let bytes = self
            .connection
            .query_row(
                "SELECT logical_bytes FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))?;
        from_i64_usize(bytes, "sessions.logical_bytes")
    }

    /// Demotes a session to the transcript tier. The lease proves nobody has
    /// the session open, so the counters this rewrites cannot race a writer.
    pub fn trim(&mut self, lease: &SessionLease) -> Result<TrimReport, SessionError> {
        let id = lease.id();
        lease.validate(&self.state_dir, id)?;
        let artifact_bytes = self.artifact_bytes(id);
        let _artifact_lock = lock_session_artifacts(&self.state_dir)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let root = root_on(&transaction, id)?;
        if crate::background::protects_session(&transaction, id)? {
            return Err(SessionError::BackgroundTasksPending { id });
        }
        let (rows, bytes) = transaction.query_row(
            "SELECT count(*), coalesce(sum(byte_count), 0) FROM tool_outputs \
             WHERE session_id = ?1 AND byte_count > ?2",
            params![id.as_bytes().as_slice(), TRIM_KEEP_OUTPUT_BYTES],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        transaction.execute(
            "DELETE FROM tool_outputs WHERE session_id = ?1 AND byte_count > ?2",
            params![id.as_bytes().as_slice(), TRIM_KEEP_OUTPUT_BYTES],
        )?;
        let hooks = trim_hooks(&transaction, id)?;
        trim_script_runs(&transaction, id)?;
        let (saved_output_rows, saved_output_bytes) = delete_session_outputs(&transaction, id)?;
        let removed_rows = from_i64_usize(rows, "trimmed tool output rows")?;
        let removed_bytes = from_i64_usize(bytes, "trimmed tool output bytes")?;
        let metadata = metadata_without(&root.metadata, [RECORD_COVERAGE_FIELD])?;
        let tool_output_count = root.tool_output_count.checked_sub(removed_rows);
        let logical_bytes = root
            .logical_bytes
            .checked_sub(removed_bytes + root.metadata.len())
            .map(|bytes| bytes + metadata.len());
        let (Some(tool_output_count), Some(logical_bytes)) = (tool_output_count, logical_bytes)
        else {
            return Err(SessionError::CorruptDatabaseValue {
                field: "sessions.tool_output_count",
                reason: "trim removed more than the root row accounts for".into(),
            });
        };
        transaction.execute(
            "UPDATE sessions SET tool_output_count = ?2, logical_bytes = ?3, metadata = ?5,\
                 trimmed_at = unixepoch(), write_version = write_version + 1 \
             WHERE id = ?1 AND write_version = ?4",
            params![
                id.as_bytes().as_slice(),
                to_i64(tool_output_count, "tool output count")?,
                to_i64(logical_bytes, "logical_bytes")?,
                root.write_version,
                metadata,
            ],
        )?;
        enqueue_cleanup_jobs(&transaction, id, &ARTIFACT_CLEANUP_KINDS)?;
        transaction.commit()?;
        drop(_artifact_lock);
        // The lease is still held, so the jobs run now instead of waiting
        // for the next repository open.
        for kind in ARTIFACT_CLEANUP_KINDS {
            self.run_cleanup_job(id, kind)?;
        }
        Ok(TrimReport {
            tool_output_rows: from_i64(rows, "trimmed tool output rows")?,
            tool_output_row_bytes: from_i64(bytes, "trimmed tool output bytes")?,
            hook_firing_rows: hooks.firing_rows,
            hook_action_rows: hooks.action_rows,
            hook_source_rows: hooks.source_rows,
            hook_bytes: hooks.bytes,
            saved_output_rows,
            saved_output_bytes,
            artifact_bytes,
        })
    }

    /// Bytes under every external artifact directory of one session. Change
    /// records are shared between sessions, so none of them count.
    pub fn artifact_bytes(&self, id: SessionId) -> u64 {
        let archive = self
            .state_dir
            .path()
            .join(super::SESSIONS_DIR)
            .join(super::ARCHIVE_DIR)
            .join(id.to_string());
        directory_bytes(&archive)
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn state_dir(&self) -> &StateDir {
        &self.state_dir
    }

    pub(crate) fn connection_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }

    pub fn checkpoint_job_owner<M: Serialize>(
        &self,
        session: SessionId,
        owner_invocation_id: &str,
        task_id: &str,
        messages: &[M],
    ) -> Result<(), SessionError> {
        self.checkpoint_job_owner_inner(session, owner_invocation_id, task_id, messages, None)
    }

    pub fn checkpoint_job_owner_runtime<M: Serialize>(
        &self,
        session: SessionId,
        owner_invocation_id: &str,
        task_id: &str,
        messages: &[M],
        retry: &RuntimeRetry<'_>,
    ) -> Result<(), SessionError> {
        self.checkpoint_job_owner_inner(
            session,
            owner_invocation_id,
            task_id,
            messages,
            Some(retry),
        )
    }

    fn checkpoint_job_owner_inner<M: Serialize>(
        &self,
        session: SessionId,
        owner_invocation_id: &str,
        task_id: &str,
        messages: &[M],
        retry: Option<&RuntimeRetry<'_>>,
    ) -> Result<(), SessionError> {
        validate_owner_checkpoint_ids(owner_invocation_id, task_id)?;
        validate_len(
            "job owner checkpoint messages",
            messages.len(),
            MAX_OWNER_CHECKPOINT_MESSAGES,
        )?;
        let mut serialized = Vec::with_capacity(messages.len());
        let mut bytes = 2usize;
        for message in messages {
            let payload = serialize_json(message, OWNER_CHECKPOINT_FIELD, MAX_PAYLOAD_BYTES)?;
            bytes = bytes
                .saturating_add(payload.len())
                .saturating_add(usize::from(!serialized.is_empty()));
            validate_len(OWNER_CHECKPOINT_FIELD, bytes, MAX_PAYLOAD_BYTES)?;
            serialized.push(payload);
        }
        let payload = format!("[{}]", serialized.join(","));
        validate_json_depth(&payload)?;
        let compressed = compress_payload(&payload)?;
        let owner = JobOwner::Child {
            invocation_id: owner_invocation_id.to_owned(),
        };
        let messages = serialized
            .into_iter()
            .map(|message| serde_json::from_str(&message).map_err(StorageError::from))
            .collect::<Result<Vec<Value>, _>>()?;
        let write = |transaction: &Transaction<'_>| {
            let existing_task: Option<String> = transaction.query_row(
            "SELECT task_id FROM job_owner_checkpoints WHERE session_id = ?1 AND invocation_id = ?2",
            params![session.as_bytes().as_slice(), owner_invocation_id],
            |row| row.get(0),
        ).optional()?;
            if existing_task
                .as_deref()
                .is_some_and(|existing| existing != task_id)
            {
                return Err(SessionError::JobOwnerTaskMismatch {
                    invocation_id: owner_invocation_id.to_owned(),
                    task_id: task_id.to_owned(),
                });
            }
            let (count, existing_bytes): (i64, i64) = transaction.query_row(
            "SELECT count(*), coalesce(sum(byte_count + length(CAST(invocation_id AS BLOB)) + length(CAST(task_id AS BLOB))), 0) FROM job_owner_checkpoints c WHERE session_id = ?1 AND invocation_id != ?2 AND NOT EXISTS (SELECT 1 FROM background_tasks b WHERE b.session_id = c.session_id AND b.invocation_id = c.invocation_id AND b.archived = 1)",
            params![session.as_bytes().as_slice(), owner_invocation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
            validate_len(
                "job owner checkpoints",
                from_i64_usize(count, OWNER_CHECKPOINT_FIELD)?.saturating_add(1),
                MAX_OWNER_CHECKPOINTS,
            )?;
            validate_len(
                "job owner checkpoint session bytes",
                from_i64_usize(existing_bytes, OWNER_CHECKPOINT_FIELD)?
                    .saturating_add(bytes)
                    .saturating_add(owner_invocation_id.len())
                    .saturating_add(task_id.len()),
                MAX_OWNER_CHECKPOINT_SESSION_BYTES,
            )?;
            transaction.execute(
            "INSERT INTO job_owner_checkpoints(session_id, invocation_id, task_id, payload, byte_count) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(session_id, invocation_id) DO UPDATE SET payload = excluded.payload, byte_count = excluded.byte_count",
            params![session.as_bytes().as_slice(), owner_invocation_id, task_id, compressed, to_i64(bytes, OWNER_CHECKPOINT_FIELD)?],
        )?;
            for message in &messages {
                accept_owned_job_event(transaction, session, &owner, message)?;
            }
            Ok(())
        };
        if let Some(retry) = retry {
            return self.runtime_transaction(retry, RUNTIME_OWNER_CHECKPOINT, Some(session), write);
        }
        let transaction =
            Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        write(&transaction)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn load_job_owner_checkpoint<M: DeserializeOwned>(
        &self,
        session: SessionId,
        owner_invocation_id: &str,
        task_id: &str,
    ) -> Result<Option<Vec<M>>, SessionError> {
        validate_owner_checkpoint_ids(owner_invocation_id, task_id)?;
        let stored: Option<Vec<u8>> = self.connection.query_row(
            "SELECT payload FROM job_owner_checkpoints WHERE session_id = ?1 AND invocation_id = ?2 AND task_id = ?3",
            params![session.as_bytes().as_slice(), owner_invocation_id, task_id],
            |row| row.get(0),
        ).optional()?;
        stored
            .map(|stored| {
                let payload =
                    zstd::bulk::decompress(&stored, MAX_PAYLOAD_BYTES).map_err(|error| {
                        SessionError::CorruptDatabaseValue {
                            field: OWNER_CHECKPOINT_FIELD,
                            reason: error.to_string(),
                        }
                    })?;
                let messages: Vec<M> =
                    serde_json::from_slice(&payload).map_err(StorageError::from)?;
                validate_len(
                    "job owner checkpoint messages",
                    messages.len(),
                    MAX_OWNER_CHECKPOINT_MESSAGES,
                )?;
                Ok(messages)
            })
            .transpose()
    }

    pub(crate) fn state_directory(&self) -> &StateDir {
        &self.state_dir
    }

    /// Payload bounds shared with the repositories that live outside this
    /// module: byte size against the canonical payload limit, then
    /// nesting depth.
    pub(crate) fn validate_payload_json(
        kind: &'static str,
        value: &str,
    ) -> Result<(), SessionError> {
        validate_len(kind, value.len(), MAX_PAYLOAD_BYTES)?;
        validate_json_depth(value)
    }

    pub(crate) fn validate_len(
        kind: &'static str,
        actual: usize,
        maximum: usize,
    ) -> Result<(), SessionError> {
        validate_len(kind, actual, maximum)
    }

    pub fn state_get<T: DeserializeOwned>(
        &self,
        scope: &str,
        key: &str,
    ) -> Result<Option<T>, SessionError> {
        self.connection
            .query_row(
                "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
                params![scope, key],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|value| deserialize_json(&value, "state value"))
            .transpose()
    }

    pub fn state_set<T: Serialize>(
        &self,
        scope: &str,
        key: &str,
        value: &T,
    ) -> Result<(), SessionError> {
        let value = serialize_json(value, "state value", MAX_METADATA_BYTES)?;
        self.connection.execute(
            "INSERT INTO state (scope, key, value, updated_at) \
             VALUES (?1, ?2, ?3, unixepoch()) \
             ON CONFLICT(scope, key) DO UPDATE SET \
                 value = excluded.value, updated_at = excluded.updated_at",
            params![scope, key, value],
        )?;
        Ok(())
    }

    pub fn state_delete(&self, scope: &str, key: &str) -> Result<bool, SessionError> {
        Ok(self.connection.execute(
            "DELETE FROM state WHERE scope = ?1 AND key = ?2",
            params![scope, key],
        )? != 0)
    }

    /// Read-modify-write under one write transaction, so two processes
    /// updating the same value cannot lose each other's change. A missing
    /// row starts from `T::default()`.
    pub fn state_update<T, R>(
        &mut self,
        scope: &str,
        key: &str,
        update: impl FnOnce(&mut T) -> R,
    ) -> Result<R, SessionError>
    where
        T: DeserializeOwned + Serialize + Default,
    {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut value: T = transaction
            .query_row(
                "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
                params![scope, key],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|value| deserialize_json(&value, "state value"))
            .transpose()?
            .unwrap_or_default();
        let result = update(&mut value);
        let value = serialize_json(&value, "state value", MAX_METADATA_BYTES)?;
        transaction.execute(
            "INSERT INTO state (scope, key, value, updated_at) \
             VALUES (?1, ?2, ?3, unixepoch()) \
             ON CONFLICT(scope, key) DO UPDATE SET \
                 value = excluded.value, updated_at = excluded.updated_at",
            params![scope, key, value],
        )?;
        transaction.commit()?;
        Ok(result)
    }

    /// Like [`Self::state_update`], but leaves the row untouched when the
    /// domain-specific update rejects its current or proposed value.
    pub fn state_try_update<T, R, E>(
        &mut self,
        scope: &str,
        key: &str,
        update: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<Result<R, E>, SessionError>
    where
        T: DeserializeOwned + Serialize + Default,
    {
        self.state_try_update_checked(scope, key, update, || Ok(()))
    }

    pub(crate) fn state_try_update_checked<T, R, E>(
        &mut self,
        scope: &str,
        key: &str,
        update: impl FnOnce(&mut T) -> Result<R, E>,
        before_commit: impl FnOnce() -> Result<(), E>,
    ) -> Result<Result<R, E>, SessionError>
    where
        T: DeserializeOwned + Serialize + Default,
    {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut value: T = transaction
            .query_row(
                "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
                params![scope, key],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|value| deserialize_json(&value, "state value"))
            .transpose()?
            .unwrap_or_default();
        let result = match update(&mut value) {
            Ok(result) => result,
            Err(error) => return Ok(Err(error)),
        };
        let value = serialize_json(&value, "state value", MAX_METADATA_BYTES)?;
        transaction.execute(
            "INSERT INTO state (scope, key, value, updated_at) \
             VALUES (?1, ?2, ?3, unixepoch()) \
             ON CONFLICT(scope, key) DO UPDATE SET \
                 value = excluded.value, updated_at = excluded.updated_at",
            params![scope, key, value],
        )?;
        if let Err(error) = before_commit() {
            return Ok(Err(error));
        }
        transaction.commit()?;
        Ok(Ok(result))
    }

    pub fn global_state_get<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, SessionError> {
        self.state_get(STATE_SCOPE_GLOBAL, key)
    }

    pub fn global_state_set<T: Serialize>(&self, key: &str, value: &T) -> Result<(), SessionError> {
        self.state_set(STATE_SCOPE_GLOBAL, key, value)
    }

    pub fn checkpoint(&self, truncate: bool) -> Result<CheckpointResult, SessionError> {
        checkpoint_on(&self.connection, truncate)
    }

    /// Reclaims up to `pages` freelist pages. Full VACUUM is never an
    /// automatic startup or write-path operation. Returns the pages freed.
    pub fn incremental_vacuum(&self, pages: u32) -> Result<u64, SessionError> {
        let freed = vacuum_pages(&self.connection, pages, |done, total| {
            PRUNE.report(PruneEvent::Reclaiming { done, total });
        })?;
        PRUNE.report(PruneEvent::Reclaimed { pages: freed });
        Ok(freed)
    }

    pub fn freelist_pages(&self) -> Result<u64, SessionError> {
        pragma_u64(&self.connection, "freelist_count")
    }

    pub fn due_cleanup_jobs(&self) -> Result<u64, SessionError> {
        let due: i64 = self.connection.query_row(
            "SELECT count(*) FROM cleanup_jobs WHERE next_attempt_ms <= unixepoch('subsec') * 1000",
            [],
            |row| row.get(0),
        )?;
        from_i64(due, "due cleanup jobs")
    }

    pub fn quick_check(&self) -> Result<(), SessionError> {
        quick_check_on(&self.connection)
    }

    pub fn save<M, U, T>(
        &mut self,
        session: &Session<M, U, T>,
        cursor: Option<&SessionCursor>,
    ) -> Result<SessionCursor, SessionError>
    where
        M: Serialize,
        U: Serialize,
        T: Serialize,
    {
        self.save_with_usage(session, cursor, &[])
            .map(|(cursor, _)| cursor)
    }

    pub fn create_computer_session<M: Serialize, U: Serialize, T: Serialize>(
        &mut self,
        session: &Session<M, U, T>,
        binding: &Binding,
        retention: Retention,
    ) -> Result<SessionCursor, HistoryError> {
        let scope = binding.scope(self)?;
        if retention == Retention::Incognito {
            return Err(HistoryError::Private);
        }
        if session.base_write_version.load(Ordering::Acquire) >= 0
            || !session.messages.is_empty()
            || !session.tool_outputs.is_empty()
            || !session.subagent_messages.is_empty()
            || session.forked_outputs.is_some()
            || session.forked_tasks.is_some()
            || session.meta.rewrite_generation != 0
        {
            return Err(HistoryError::NotNew);
        }
        let pin = (scope, retention == Retention::Hub);
        Ok(self.save_full(session, None, &[], &[], Some(pin))?.0)
    }

    /// [`SessionDatabase::save`], committing `usage` with the snapshot so one
    /// commit carries both. The inner result says whether the entries were
    /// written; the snapshot commits either way.
    pub fn save_with_usage<M, U, T>(
        &mut self,
        session: &Session<M, U, T>,
        cursor: Option<&SessionCursor>,
        usage: &[LedgerEntry<'_>],
    ) -> Result<(SessionCursor, Result<(), SessionError>), SessionError>
    where
        M: Serialize,
        U: Serialize,
        T: Serialize,
    {
        self.save_with_journal(session, cursor, usage, &[])
    }

    /// [`SessionDatabase::save_with_usage`], journaling the hub deliveries
    /// this snapshot admits in the same transaction, so each is recorded
    /// exactly when the observation it produced commits. A journal failure
    /// fails the save; a digest mismatch is logged and leaves the stored
    /// record.
    pub fn save_with_journal<M, U, T>(
        &mut self,
        session: &Session<M, U, T>,
        cursor: Option<&SessionCursor>,
        usage: &[LedgerEntry<'_>],
        journal: &[JournalEntry],
    ) -> Result<(SessionCursor, Result<(), SessionError>), SessionError>
    where
        M: Serialize,
        U: Serialize,
        T: Serialize,
    {
        if let Some(cursor) = cursor {
            if cursor.session_id != session.id {
                return Err(SessionError::IdMismatch {
                    log_id: cursor.session_id,
                    given_id: session.id,
                });
            }
            let base_write_version = session.base_write_version.load(Ordering::Acquire);
            if base_write_version != cursor.write_version {
                return Err(SessionError::ConcurrentSessionWriter {
                    id: session.id,
                    expected: base_write_version,
                    actual: cursor.write_version,
                });
            }
        }
        // Epoch and rewrite stamps classify append safety in memory; the
        // persisted version remains authoritative across processes.
        if let Some(cursor) = cursor
            && let Some(targets) = RewriteTargets::since(session, cursor)
        {
            return self.save_changes(session, cursor, &targets, usage, journal);
        }
        self.save_full(
            session,
            cursor.map(SessionCursor::write_version),
            usage,
            journal,
            None,
        )
    }

    pub fn recreate<M, U, T>(
        &mut self,
        session: &Session<M, U, T>,
        recreation: &SessionRecreation,
    ) -> Result<SessionCursor, SessionError>
    where
        M: Serialize,
        U: Serialize,
        T: Serialize,
    {
        if recreation.session_id != session.id {
            return Err(SessionError::IdMismatch {
                log_id: recreation.session_id,
                given_id: session.id,
            });
        }
        if !session.is_fully_read() {
            return Err(SessionError::DeferredRows { id: session.id });
        }
        let deleted_write_version = recreation.deleted_write_version;
        let mut timing = WriteTiming::start(RECREATE_OPERATION, Some(session.id));
        validate_scalars(session)?;
        let mut serialized = SerializedSession::new(session)?;
        timing.count(serialized.row_count(), serialized.logical_bytes);
        // Cleanup performs slow filesystem work outside SQLite. This lock
        // closes the gap between its tombstone check and deletion so a new
        // canonical generation cannot commit until old cleanup has finished.
        let _artifact_lock = lock_session_artifacts(&self.state_dir)?;
        timing.begin();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        timing.acquired();
        match root_on(&transaction, session.id) {
            Ok(_) => return Err(SessionError::AlreadyExists { id: session.id }),
            Err(SessionError::Storage(StorageError::NotFound(_))) => {}
            Err(error) => return Err(error),
        }
        let previous_root_bytes = serialized.root.bytes();
        serialized
            .root
            .replace_permissions(&transaction, recreation.permissions.as_deref())?;
        serialized.logical_bytes =
            serialized.logical_bytes - previous_root_bytes + serialized.root.bytes();
        // Ordinary saves may never cross a tombstone. Only the writer that
        // completed the ordered delete receives the recreation token; advancing
        // its version prevents an old generation from matching a new one.
        match deleted_version(&transaction, session.id)? {
            Some(actual) if actual == deleted_write_version => {}
            Some(actual) => {
                return Err(SessionError::ConcurrentSessionWriter {
                    id: session.id,
                    expected: deleted_write_version,
                    actual,
                });
            }
            None => return Err(StorageError::NotFound(session.id.to_string()).into()),
        }
        let write_version = deleted_write_version.checked_add(1).ok_or_else(|| {
            SessionError::CorruptDatabaseValue {
                field: "session_tombstones.deleted_version",
                reason: "write version overflow".into(),
            }
        })?;
        let space = recreation.space.or(session.space);
        insert_root(&transaction, &self.state_dir, session, space, &serialized)?;
        transaction.execute(
            "UPDATE sessions SET write_version = ?2, permission_generation = ?3 WHERE id = ?1",
            params![
                session.id.as_bytes().as_slice(),
                write_version,
                to_i64(recreation.permission_generation, "permission generation")?
                    .checked_add(1)
                    .ok_or_else(|| SessionError::CorruptDatabaseValue {
                        field: "permission generation",
                        reason: "generation overflow".into()
                    })?
            ],
        )?;
        insert_children(&transaction, session, &serialized, &HashMap::new())?;
        transaction.execute(
            "DELETE FROM session_tombstones WHERE session_id = ?1",
            params![session.id.as_bytes().as_slice()],
        )?;
        transaction.execute(
            "DELETE FROM cleanup_jobs WHERE session_id = ?1",
            params![session.id.as_bytes().as_slice()],
        )?;
        timing.committing();
        transaction.commit()?;
        drop(timing);
        session
            .base_write_version
            .store(write_version, Ordering::Release);
        session
            .write_version
            .store(write_version, Ordering::Release);
        Ok(SessionCursor::new(
            session,
            write_version,
            serialized.logical_bytes,
            serialized.root_bytes(),
            serialized.task_spec_bytes(),
            RowDigests::new(session, &serialized.task_specs),
        ))
    }

    pub fn load<M, U, T>(&self, id: SessionId) -> Result<Session<M, U, T>, SessionError>
    where
        M: DeserializeOwned + Send,
        U: DeserializeOwned + Default + Send,
        T: DeserializeOwned + Send,
    {
        self.load_with_cursor(id).map(|(session, _)| session)
    }

    pub fn load_with_cursor<M, U, T>(
        &self,
        id: SessionId,
    ) -> Result<(Session<M, U, T>, SessionCursor), SessionError>
    where
        M: DeserializeOwned + Send,
        U: DeserializeOwned + Default + Send,
        T: DeserializeOwned + Send,
    {
        // Root counters, payload rows, and the resulting cursor must describe
        // one snapshot; mixing autocommit reads can lose references.
        let transaction = self.connection.unchecked_transaction()?;
        let loaded = load_on(&transaction, id, eager_load_limit())?;
        transaction.commit()?;
        Ok(loaded)
    }

    /// A session as a reader shows it, read in one snapshot: its conversation
    /// and what it records about it, with the tool outputs and records of only
    /// the calls `shown` names, and without its subagents' conversations. It is
    /// never saved back.
    pub fn load_shown<M, U, T>(
        &self,
        id: SessionId,
        shown: impl FnOnce(&Session<M, U, T>) -> Vec<String>,
    ) -> Result<Session<M, U, T>, SessionError>
    where
        M: DeserializeOwned + Send,
        U: DeserializeOwned + Default + Send,
        T: DeserializeOwned + Send,
    {
        let transaction = self.connection.unchecked_transaction()?;
        let session = shown_on(&transaction, id, shown)?;
        transaction.commit()?;
        Ok(session)
    }

    /// [`SessionDatabase::load_shown`] as an open reads, retrying while a
    /// writer holds the database as [`SessionOpenRetry`] allows.
    pub fn load_shown_for_session<M, U, T>(
        &self,
        id: SessionId,
        retry: &SessionOpenRetry<'_>,
        shown: impl Fn(&Session<M, U, T>) -> Vec<String>,
    ) -> Result<Session<M, U, T>, SessionError>
    where
        M: DeserializeOwned + Send,
        U: DeserializeOwned + Default + Send,
        T: DeserializeOwned + Send,
    {
        self.session_read_transaction(retry, |transaction| shown_on(transaction, id, &shown))
    }

    /// One rich tool output, read without the session around it. An output
    /// this build cannot read is none, as a load leaves it out.
    pub fn tool_output<T: DeserializeOwned>(
        &self,
        session: SessionId,
        tool_id: &str,
    ) -> Result<Option<T>, SessionError> {
        let Some(stored) = self
            .connection
            .query_row(
                "SELECT payload FROM tool_outputs WHERE session_id = ?1 AND tool_id = ?2",
                params![session.as_bytes().as_slice(), tool_id],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        Ok(decode_readable_payload(&stored, "payload")?
            .inspect_err(|error| {
                warn!(session_id = %session, tool_id, error, "skipping a stored tool output this build cannot read");
            })
            .ok())
    }

    pub fn tool_record(
        &self,
        session: SessionId,
        tool_id: &str,
    ) -> Result<Option<ToolCallRecord>, SessionError> {
        let stored: Option<String> = self
            .connection
            .query_row(
                "SELECT record FROM tool_outputs WHERE session_id = ?1 AND tool_id = ?2",
                params![session.as_bytes().as_slice(), tool_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok(stored.and_then(|text| serde_json::from_str(&text)
            .inspect_err(|error| warn!(session_id = %session, tool_id, %error, "skipping a stored tool record this build cannot read"))
            .ok()))
    }

    /// What the subagent turn `prompt` started spent and how long it took,
    /// whichever run of `session` it belongs to. A turn of the main
    /// conversation is not a subagent's.
    pub fn subagent_turn_totals(
        &self,
        session: SessionId,
        prompt: MessageId,
    ) -> Result<Option<TurnTotals>, SessionError> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {TURN_TOTALS_COLUMNS} FROM turn_totals \
             WHERE session_id = ?1 AND prompt_id = ?2 AND invocation_id IS NOT NULL"
        ))?;
        let mut rows = statement.query(params![
            session.as_bytes().as_slice(),
            prompt.as_bytes().as_slice()
        ])?;
        rows.next()?.map(turn_totals_of).transpose()
    }

    pub fn load_with_cursor_for_session<M, U, T>(
        &self,
        id: SessionId,
        retry: &SessionOpenRetry<'_>,
    ) -> Result<(Session<M, U, T>, SessionCursor), SessionError>
    where
        M: DeserializeOwned + Send,
        U: DeserializeOwned + Default + Send,
        T: DeserializeOwned + Send,
    {
        self.session_read_transaction(retry, |transaction| {
            load_on(transaction, id, eager_load_limit())
        })
    }

    /// [`SessionDatabase::load_with_cursor_for_session`] reading in only the
    /// tool outputs and subagent histories `wanted` names, asked again after
    /// each read. The rest stays stored and unread: every save keeps it, and
    /// [`SessionDatabase::hydrate`] reads it in.
    pub fn load_selective_for_session<M, U, T>(
        &self,
        id: SessionId,
        retry: &SessionOpenRetry<'_>,
        wanted: impl Fn(&Session<M, U, T>) -> SessionRows,
    ) -> Result<(Session<M, U, T>, SessionCursor), SessionError>
    where
        M: DeserializeOwned + Send,
        U: DeserializeOwned + Default + Send,
        T: DeserializeOwned + Send,
    {
        self.session_read_transaction(retry, |transaction| selective_on(transaction, id, &wanted))
    }

    /// [`SessionDatabase::load_selective_for_session`] that can also project
    /// unread streams into `E` from their [`StreamFacts`], read from beside
    /// the stream where the record keeps them and decoded from its items
    /// where not. Each ask of `wanted` sees the streams projected so far; the
    /// load answers them with the session they stay unread in.
    pub fn load_projecting_for_session<M, U, T, E>(
        &self,
        id: SessionId,
        retry: &SessionOpenRetry<'_>,
        wanted: impl Fn(&Session<M, U, T>, &HashMap<String, E>) -> ProjectedRows,
    ) -> Result<Projected<M, U, T, E>, SessionError>
    where
        M: DeserializeOwned + Send,
        U: DeserializeOwned + Default + Send,
        T: DeserializeOwned + Send,
        E: From<StreamFacts>,
    {
        self.session_read_transaction(retry, |transaction| projecting_on(transaction, id, &wanted))
    }

    /// [`SessionDatabase::load_projecting_for_session`] that also answers, from the same
    /// snapshot, the outputs and records of the calls `shown` names as
    /// [`SessionDatabase::load_shown`] holds them, for a reader that shows the session it loads.
    pub fn load_projecting_shown_for_session<M, U, T, E>(
        &self,
        id: SessionId,
        retry: &SessionOpenRetry<'_>,
        wanted: impl Fn(&Session<M, U, T>, &HashMap<String, E>) -> ProjectedRows,
        shown: impl Fn(&Session<M, U, T>) -> Vec<String>,
    ) -> Result<ProjectedShown<M, U, T, E>, SessionError>
    where
        M: DeserializeOwned + Send,
        U: DeserializeOwned + Default + Send,
        T: DeserializeOwned + Send,
        E: From<StreamFacts>,
    {
        self.session_read_transaction(retry, |transaction| {
            let projected = projecting_on(transaction, id, &wanted)?;
            let calls = shown(&projected.session);
            let outputs = shown_outputs_on(transaction, &projected.session, &calls)?;
            Ok((projected, outputs))
        })
    }

    /// Reads in the outputs of the calls `rows` names, and of the calls
    /// nested in them, and the histories of its streams, where `session`
    /// holds them unread. What the next save writes does not change.
    pub fn hydrate<M, U, T>(
        &self,
        session: &mut Session<M, U, T>,
        rows: &SessionRows,
    ) -> Result<(), SessionError>
    where
        M: DeserializeOwned + Send,
        T: DeserializeOwned + Send,
    {
        if !names_unread(session, rows) {
            return Ok(());
        }
        let transaction = self.connection.unchecked_transaction()?;
        hydrate_rows_on(&transaction, session, rows)?;
        transaction.commit()?;
        Ok(())
    }

    /// Reads in everything `session` holds unread, refusing rows the record
    /// no longer stores as `session` found them.
    pub fn hydrate_all<M, U, T>(&self, session: &mut Session<M, U, T>) -> Result<(), SessionError>
    where
        M: DeserializeOwned + Send,
        T: DeserializeOwned + Send,
    {
        if session.is_fully_read() {
            return Ok(());
        }
        let transaction = self.connection.unchecked_transaction()?;
        if session.deferred_tool_output_count() > 0 {
            let outputs = query_tool_outputs::<T>(&transaction, session.id)?;
            session.adopt_outputs(outputs.readable, outputs.unreadable, outputs.records);
        }
        let record_ids: Vec<String> = session.deferred.records.iter().cloned().collect();
        read_unread_records(&transaction, session, &record_ids)?;
        let unread: Vec<String> = session.deferred_streams().cloned().collect();
        adopt_streams(
            session,
            query_stream_histories::<M>(&transaction, session.id, &unread)?,
        )?;
        transaction.commit()?;
        if !session.is_fully_read() {
            return Err(SessionError::StaleUnreadRows { id: session.id });
        }
        Ok(())
    }

    /// Hands `each` the stored history of each of `streams`, decoded as `M`,
    /// which may read only part of an item, one stream at a time and all from
    /// one read of the record. Refuses a stream that holds no items.
    pub fn each_subagent_history<M: DeserializeOwned + Send>(
        &self,
        session: SessionId,
        streams: &[String],
        mut each: impl FnMut(Vec<M>),
    ) -> Result<(), SessionError> {
        let transaction = self.connection.unchecked_transaction()?;
        for stream in streams {
            for (_, items) in
                query_stream_histories(&transaction, session, slice::from_ref(stream))?
            {
                if items.is_empty() {
                    return Err(SessionError::StaleUnreadRows { id: session });
                }
                each(items);
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Fills in one bounded batch of the facts `backfill`'s session lacks
    /// for rows written before the record kept them. The batch is read
    /// outside the write lock, then written in one short transaction unless
    /// the session was written since. It changes nothing a save or a reader
    /// of the session's payloads sees.
    pub fn backfill_projections(
        &mut self,
        backfill: &mut ProjectionBackfill,
    ) -> Result<BackfillStep, SessionError> {
        projections::backfill_step(&mut self.connection, backfill)
    }

    /// Clears the facts kept beside session `id`'s rows, as a record written
    /// before they existed holds none.
    #[cfg(any(test, debug_assertions))]
    pub fn forget_projections(&self, id: SessionId) -> Result<(), SessionError> {
        projections::forget(&self.connection, id)
    }

    fn session_read_transaction<T>(
        &self,
        retry: &SessionOpenRetry<'_>,
        mut read: impl FnMut(&Transaction<'_>) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        self.connection.busy_timeout(Duration::ZERO)?;
        retry.run(SESSION_OPEN_READ, || {
            let transaction = self.connection.unchecked_transaction()?;
            let result = (|| {
                let value = read(&transaction)?;
                retry.check(SESSION_OPEN_READ)?;
                transaction.commit()?;
                Ok(value)
            })();
            if result.is_err() && !self.connection.is_autocommit() {
                self.connection
                    .execute_batch("ROLLBACK")
                    .map_err(|source| SessionError::SessionOpenRollback {
                        operation: SESSION_OPEN_READ,
                        source,
                    })?;
            }
            result
        })
    }

    pub fn list(&self, cwd: &str) -> Result<Vec<SessionSummary>, SessionError> {
        // Listing is intentionally scalar-only; payload tables are never joined
        // merely to render or select a session.
        let mut statement = self.connection.prepare(
            "SELECT id, title, updated_at FROM sessions \
             WHERE cwd = ?1 ORDER BY updated_at DESC, id DESC",
        )?;
        let mut rows = statement.query(params![cwd])?;
        let mut summaries = Vec::new();
        while let Some(row) = rows.next()? {
            summaries.push(SessionSummary {
                id: id_from_row(row, 0)?,
                title: row.get(1)?,
                updated_at: from_i64(row.get(2)?, "sessions.updated_at")?,
            });
        }
        Ok(summaries)
    }

    pub fn local_session_locations(&self) -> Result<Vec<SessionLocation>, SessionError> {
        local_session_locations_on(&self.connection, None)
    }

    /// Up to `limit` local sessions, optionally only those in `cwd`, the
    /// archived ones alone or the others, starting after the key a previous
    /// page ended on. The pinned ones come first by their place, then the
    /// rest newest first, as the projects listing orders them.
    pub fn local_session_page(
        &self,
        cwd: Option<&str>,
        archived: bool,
        after: Option<&ListingKey>,
        limit: usize,
    ) -> Result<Vec<SessionListing>, SessionError> {
        let after_updated = after
            .map(|key| to_i64(key.updated_at, "sessions.updated_at"))
            .transpose()?;
        let mut statement = self.connection.prepare(LOCAL_SESSION_PAGE_QUERY)?;
        let mut rows = statement.query(params![
            cwd,
            archived,
            after.and_then(|key| key.pin_order),
            after_updated,
            after.map(|key| key.id.as_bytes().to_vec()),
            to_i64(limit, "session page limit")?,
        ])?;
        let mut listings = Vec::new();
        while let Some(row) = rows.next()? {
            listings.push(SessionListing {
                id: id_from_row(row, 0)?,
                title: row.get(1)?,
                cwd: row.get(2)?,
                model: row.get(3)?,
                updated_at: from_i64(row.get(4)?, "sessions.updated_at")?,
                arrangement: SessionArrangement {
                    pin_order: row.get(5)?,
                    archived_at: row
                        .get::<_, Option<i64>>(6)?
                        .map(|at| from_i64(at, "sessions.archived_at"))
                        .transpose()?,
                },
                space: row
                    .get::<_, Option<String>>(7)?
                    .map(|space| spaces::parse_space(&space))
                    .transpose()?,
            });
        }
        Ok(listings)
    }

    /// Local sessions working in `root` or anywhere below it. Matched as a
    /// range of the index rather than with `LIKE`, which folds ASCII case and
    /// reads `%` and `_` in a path as wildcards.
    pub fn local_sessions_under(&self, root: &Path) -> Result<Vec<SessionLocation>, SessionError> {
        let root = root.to_string_lossy();
        let mut statement = self.connection.prepare(
            "SELECT id, title, cwd, updated_at, write_version FROM sessions \
             WHERE cwd = ?1 OR (cwd >= ?2 AND cwd < ?3) \
             ORDER BY updated_at DESC, id DESC",
        )?;
        let mut rows = statement.query(params![
            root,
            format!("{root}{MAIN_SEPARATOR}"),
            format!("{root}{AFTER_SEPARATOR}"),
        ])?;
        let mut locations = Vec::new();
        while let Some(row) = rows.next()? {
            locations.push(session_location_from_row(row)?);
        }
        Ok(locations)
    }

    /// The session whose pending revert keeps `moving` from leaving `cwd`,
    /// which [`Self::relocate_sessions`] refuses with
    /// [`SessionError::RelocationBlocked`].
    pub fn relocation_revert_blocker(
        &self,
        cwd: &str,
        moving: &[SessionId],
    ) -> Result<Option<SessionId>, SessionError> {
        relocation_revert_blocker_on(&self.connection, cwd, |id| moving.contains(&id))
    }

    pub fn relocate_sessions(
        &mut self,
        request: &SessionRelocation,
    ) -> Result<SessionRelocationResult, SessionError> {
        self.relocate_sessions_with_tabs(request, &None)
    }

    pub fn relocate_sessions_with_tabs(
        &mut self,
        request: &SessionRelocation,
        destination_tabs: &Option<WorkspaceTabs>,
    ) -> Result<SessionRelocationResult, SessionError> {
        validate_relocation_paths(request.source_cwd.as_deref(), &request.destination)?;
        if request.include_project_usage && request.source_cwd.is_none() {
            return Err(SessionError::ProjectUsageRequiresSource);
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids: HashSet<_> = request.sessions.iter().map(|session| session.id).collect();
        if ids.len() != request.sessions.len() {
            return Err(SessionError::RelocationSelectionChanged);
        }
        if let Some(source) = &request.source_cwd {
            let members = local_session_locations_on(&transaction, Some(source))?;
            if members.len() != ids.len()
                || members.iter().any(|session| !ids.contains(&session.id))
            {
                return Err(SessionError::RelocationSelectionChanged);
            }
        }
        let mut sources: HashMap<&str, HashSet<SessionId>> = HashMap::new();
        for expected in &request.sessions {
            ensure_write_version(&transaction, expected.id, expected.write_version)?;
            let root = root_on(&transaction, expected.id)?;
            if root.format_version != SESSION_VERSION {
                return Err(SessionError::VersionMismatch {
                    found: root.format_version,
                    expected: SESSION_VERSION,
                });
            }
            if root.cwd != expected.cwd
                || request
                    .source_cwd
                    .as_ref()
                    .is_some_and(|source| source != &root.cwd)
            {
                return Err(SessionError::RelocationSelectionChanged);
            }
            if root.cwd == request.destination {
                continue;
            }
            if !sources.contains_key(expected.cwd.as_str())
                && let Some(id) = relocation_revert_blocker_on(&transaction, &expected.cwd, |id| {
                    ids.contains(&id)
                })?
            {
                return Err(SessionError::RelocationBlocked {
                    id,
                    reason: RELOCATION_PENDING_REVERT,
                });
            }
            if hook_running(&transaction, expected.id)? {
                return Err(SessionError::RelocationBlocked {
                    id: expected.id,
                    reason: RELOCATION_HOOK,
                });
            }
            if crate::background::protects_session(&transaction, expected.id)? {
                return Err(SessionError::BackgroundTasksPending { id: expected.id });
            }
            let plan_fields: &[&str] = if request.keep_plan {
                &[]
            } else {
                &RELOCATION_PLAN_FIELDS
            };
            let metadata = metadata_without(
                &root.metadata,
                RELOCATION_WORKSPACE_FIELDS
                    .iter()
                    .chain(plan_fields)
                    .copied(),
            )?;
            let changed = transaction.execute(
                "UPDATE sessions SET cwd = ?1, write_version = write_version + 1, \
                 metadata = ?2, logical_bytes = logical_bytes - length(CAST(metadata AS BLOB)) \
                 + length(CAST(?2 AS BLOB)) WHERE id = ?3 AND write_version = ?4",
                params![
                    request.destination,
                    metadata,
                    expected.id.as_bytes().as_slice(),
                    expected.write_version
                ],
            )?;
            if changed != 1 {
                return Err(SessionError::RelocationSelectionChanged);
            }
            relocate_hooks(&transaction, expected.id)?;
            sources
                .entry(&expected.cwd)
                .or_default()
                .insert(expected.id);
        }
        let moved = sources.values().map(HashSet::len).sum();
        let project_usage = if moved > 0 && request.include_project_usage {
            request
                .source_cwd
                .as_deref()
                .map(|source| relocate_project_usage_on(&transaction, source, &request.destination))
                .transpose()?
        } else {
            None
        };
        for (source, moved) in &sources {
            remove_relocated_workspace_tabs(&transaction, source, moved)?;
        }
        if moved > 0
            && let Some(tabs) = destination_tabs
        {
            write_relocated_workspace_tabs(&transaction, &request.destination, tabs)?;
        }
        transaction.commit()?;
        Ok(SessionRelocationResult {
            sessions_moved: moved,
            project_usage,
        })
    }

    /// Whether any session was ever saved, in any directory.
    pub fn has_sessions(&self) -> Result<bool, SessionError> {
        Ok(self
            .connection
            .query_row("SELECT EXISTS(SELECT 1 FROM sessions)", [], |row| {
                row.get(0)
            })?)
    }

    /// The sessions among `ids` that were saved.
    pub fn saved_among(
        &self,
        ids: impl IntoIterator<Item = SessionId>,
    ) -> Result<HashSet<SessionId>, SessionError> {
        let mut statement = self
            .connection
            .prepare("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)")?;
        let mut saved = HashSet::new();
        for id in ids {
            if statement.query_row(params![id.as_bytes().as_slice()], |row| row.get(0))? {
                saved.insert(id);
            }
        }
        Ok(saved)
    }

    /// The newest session in `cwd`, of `space` when one is given. One saved
    /// without a space is General's.
    pub fn latest_id(
        &self,
        cwd: &str,
        space: Option<SpaceId>,
    ) -> Result<Option<SessionId>, SessionError> {
        self.connection
            .query_row(
                "SELECT id FROM sessions WHERE cwd = ?1 \
                 AND (?2 IS NULL OR coalesce(space_id, ?3) = ?2) \
                 ORDER BY updated_at DESC, id DESC LIMIT 1",
                params![
                    cwd,
                    space.map(|space| space.to_string()),
                    spaces::GENERAL.to_string()
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .map(|bytes| id_from_bytes(&bytes, "sessions.id"))
            .transpose()
    }

    /// SQLite's `data_version`: it changes whenever another connection
    /// commits to the database, so a reader polls it to learn of a write
    /// without reading what changed.
    pub fn data_version(&self) -> Result<i64, SessionError> {
        Ok(self
            .connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }

    /// A hash of what a list of sessions shows, in the order it lists them,
    /// which moves as a session is added, deleted, renamed, moved, pinned,
    /// archived, or saved past another, and stays as a save keeps the order or
    /// anything else is written. Stable within a process only.
    pub fn listing_fingerprint(&self) -> Result<u64, SessionError> {
        let mut statement = self.connection.prepare(LISTING_FINGERPRINT_QUERY)?;
        let columns = statement.column_count();
        let mut rows = statement.query([])?;
        let mut hasher = DefaultHasher::new();
        while let Some(row) = rows.next()? {
            for column in 0..columns {
                match row.get_ref(column)? {
                    ValueRef::Null => hasher.write_u8(0),
                    ValueRef::Integer(integer) => integer.hash(&mut hasher),
                    ValueRef::Real(real) => real.to_bits().hash(&mut hasher),
                    ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.hash(&mut hasher),
                }
            }
        }
        Ok(hasher.finish())
    }

    pub fn write_version(&self, id: SessionId) -> Result<Option<i64>, SessionError> {
        Ok(self
            .connection
            .query_row(
                "SELECT write_version FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The write version and permission generation of a session, which together move on
    /// every change to its record. `None` for no session.
    pub fn record_versions(&self, id: SessionId) -> Result<Option<(i64, u64)>, SessionError> {
        self.connection
            .query_row(
                "SELECT write_version, permission_generation FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .map(|(write_version, generation)| {
                Ok((
                    write_version,
                    from_i64(generation, "sessions.permission_generation")?,
                ))
            })
            .transpose()
    }

    /// The title a session is listed under. `None` for no session.
    pub fn session_title(&self, id: SessionId) -> Result<Option<String>, SessionError> {
        Ok(self
            .connection
            .query_row(
                "SELECT title FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The `provider/model` that session `id` sends its requests to. `None`
    /// for no session.
    pub fn session_model(&self, id: SessionId) -> Result<Option<String>, SessionError> {
        Ok(self
            .connection
            .query_row(
                "SELECT model FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// What session `id` used, as its usage files it.
    pub fn used_by_session(&self, id: SessionId) -> Result<UsedBySession, SessionError> {
        let mut tools = self.connection.prepare_cached(
            "SELECT tool, source FROM session_tool_usage WHERE session_id = ?1 AND outcome = ?2",
        )?;
        let answered = params![id.as_bytes().as_slice(), ToolOutcome::Ok.storage_name()];
        let tools = tools.query_map(answered, |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut models = self
            .connection
            .prepare_cached("SELECT model FROM model_usage WHERE session_id = ?1")?;
        let models = models.query_map([id.as_bytes().as_slice()], |row| row.get(0))?;
        Ok(UsedBySession {
            tools: tools.collect::<Result<_, _>>()?,
            models: models.collect::<Result<_, _>>()?,
        })
    }

    /// The messaging name a session saved: the one its user chose, else the one its title gave
    /// it. `None` for no session, or one that saved neither.
    pub fn saved_messaging_name(&self, id: SessionId) -> Result<Option<String>, SessionError> {
        Ok(self
            .connection
            .query_row(
                "SELECT coalesce(metadata ->> '$.peer_controls.handle', \
                 metadata ->> '$.peer_controls.derived_handle') FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Where the usage ledger last placed each directory it names, which it
    /// still tells once the directory is gone.
    pub fn recorded_places(&self) -> Result<HashMap<String, Place>, SessionError> {
        Ok(SessionPlaces::read(&self.connection)?.0)
    }

    /// Where a session works. `None` for no session.
    pub fn local_session_cwd(&self, id: SessionId) -> Result<Option<String>, SessionError> {
        Ok(self
            .connection
            .query_row(
                "SELECT cwd FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn delete(
        &mut self,
        id: SessionId,
        expected_write_version: Option<i64>,
    ) -> Result<SessionRecreation, SessionError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored = transaction
            .query_row(
                "SELECT write_version, metadata -> '$.structured_permission_rules', permission_generation FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, i64>(2)?)),
            )
            .optional()?;
        let actual = stored.as_ref().map(|(version, _, _)| *version);
        let permission_generation = from_i64(
            stored.as_ref().map_or(0, |(_, _, generation)| *generation),
            "sessions.permission_generation",
        )?;
        let permissions = stored.and_then(|(_, permissions, _)| permissions);
        if let (Some(expected), Some(actual)) = (expected_write_version, actual)
            && expected != actual
        {
            return Err(SessionError::ConcurrentSessionWriter {
                id,
                expected,
                actual,
            });
        }
        let removed_existing = actual.is_some();
        let space = session_space(&transaction, id)?;
        let deleted_write_version = match (actual, deleted_version(&transaction, id)?) {
            (Some(version), _) => version,
            (None, None) if expected_write_version.is_none() => -1,
            (None, _) => return Err(StorageError::NotFound(id.to_string()).into()),
        };
        bump_linked_board_clocks(&transaction, id)?;
        let indexed: bool = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM history_search_docs WHERE session_id = ?1)",
            params![id.as_bytes().as_slice()],
            |row| row.get(0),
        )?;
        if indexed {
            transaction.execute(STOP_MERGING, [])?;
        }
        transaction.execute(
            "DELETE FROM sessions WHERE id = ?1",
            params![id.as_bytes().as_slice()],
        )?;
        if indexed {
            transaction.execute(RESUME_MERGING, [])?;
        }
        transaction.execute(
            "INSERT INTO session_tombstones (session_id, deleted_version) \
             VALUES (?1, ?2) \
             ON CONFLICT(session_id) DO UPDATE SET deleted_version = excluded.deleted_version",
            params![id.as_bytes().as_slice(), deleted_write_version],
        )?;
        // Queue external work before commit so a crash can leak artifacts only
        // temporarily; a later repository open resumes these idempotent jobs.
        enqueue_cleanup_jobs(&transaction, id, &DELETION_CLEANUP_KINDS)?;
        transaction.commit()?;
        if indexed && let Err(error) = self.connection.execute(MERGE_ONCE, []) {
            warn!(session_id = %id, %error, "history index not merged after a deletion");
        }
        Ok(SessionRecreation {
            session_id: id,
            deleted_write_version,
            removed_existing,
            permissions,
            permission_generation,
            space,
        })
    }

    pub fn tombstone_version(&self, id: SessionId) -> Result<Option<i64>, SessionError> {
        Ok(self
            .connection
            .query_row(
                "SELECT deleted_version FROM session_tombstones WHERE session_id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn persisted_session_ids(&self) -> Result<Vec<SessionId>, SessionError> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM sessions ORDER BY id")?;
        let mut rows = statement.query([])?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            ids.push(id_from_row(row, 0)?);
        }
        Ok(ids)
    }

    /// Every session with the directory it works in.
    pub fn session_directories(&self) -> Result<Vec<(SessionId, String)>, SessionError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, cwd FROM sessions ORDER BY id")?;
        let mut rows = statement.query([])?;
        let mut sessions = Vec::new();
        while let Some(row) = rows.next()? {
            sessions.push((id_from_row(row, 0)?, row.get(1)?));
        }
        Ok(sessions)
    }

    /// The change stores some session's file revert reads, by store key.
    pub(super) fn record_coverage_stores(&self) -> Result<HashSet<String>, SessionError> {
        let mut statement = self.connection.prepare(
            "SELECT DISTINCT json_extract(metadata, ?1) FROM sessions \
             WHERE json_extract(metadata, ?1) IS NOT NULL",
        )?;
        let mut rows = statement.query(params![RECORD_COVERAGE_STORE_PATH])?;
        let mut stores = HashSet::new();
        while let Some(row) = rows.next()? {
            stores.insert(row.get(0)?);
        }
        Ok(stores)
    }

    pub(crate) fn visit_payload_json(
        &self,
        id: SessionId,
        mut visit: impl FnMut(&str),
    ) -> Result<(), SessionError> {
        // Orphan cleanup treats this as a reference snapshot. Separate
        // autocommit queries could miss a reference moved between collections.
        let transaction = self.connection.unchecked_transaction()?;
        let metadata = transaction
            .query_row(
                "SELECT metadata FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| SessionError::Storage(StorageError::NotFound(id.to_string())))?;
        visit(&metadata);
        for sql in [
            "SELECT payload FROM main_history_items WHERE session_id = ?1",
            "SELECT payload FROM tool_outputs WHERE session_id = ?1",
            "SELECT payload FROM subagent_history_items WHERE session_id = ?1",
            "SELECT payload FROM job_owner_checkpoints WHERE session_id = ?1",
            "SELECT payload FROM background_transcripts WHERE session_id = ?1",
        ] {
            let mut statement = transaction.prepare(sql)?;
            let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
            while let Some(row) = rows.next()? {
                let payload = payload_from_row(row, 0, "payload")?;
                visit(&payload);
            }
        }
        {
            let mut statement = transaction
                .prepare("SELECT payload FROM background_tasks WHERE session_id = ?1")?;
            let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
            while let Some(row) = rows.next()? {
                let payload: String = row.get(0)?;
                visit(&payload);
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Runs every due cleanup job. Returns how many completed.
    pub fn process_cleanup_jobs(&mut self) -> Result<u64, SessionError> {
        // Cleanup is durable work, not an event history: successful rows are
        // removed, while failures retain only bounded retry metadata.
        let jobs = {
            let mut statement = self.connection.prepare(
                "SELECT session_id, kind FROM cleanup_jobs \
                 WHERE next_attempt_ms <= unixepoch('subsec') * 1000 ORDER BY id",
            )?;
            let mut rows = statement.query([])?;
            let mut jobs = Vec::new();
            while let Some(row) = rows.next()? {
                jobs.push((id_from_row(row, 0)?, row.get::<_, String>(1)?));
            }
            jobs
        };
        let mut completed = 0;
        for (id, kind) in jobs {
            if kind == LEGACY_SNAPSHOT_CLEANUP {
                self.remove_cleanup_job(id, &kind)?;
                continue;
            }
            if !DELETION_CLEANUP_KINDS.contains(&kind.as_str()) {
                self.record_cleanup_failure(id, &kind, UNKNOWN_CLEANUP_KIND)?;
                continue;
            }
            match self.cleanup_guard(id, &kind)? {
                CleanupGuard::Stale => self.remove_cleanup_job(id, &kind)?,
                CleanupGuard::Deleted => completed += u64::from(self.run_cleanup_job(id, &kind)?),
                // A trimmed session may be reopened at any time. Holding its
                // lease during deletion keeps new artifacts out of harm's way,
                // and the lease precedes the artifact lock as it does in trim.
                CleanupGuard::Trimmed => match SessionLease::acquire(&self.state_dir, id) {
                    Ok(_lease) => completed += u64::from(self.run_cleanup_job(id, &kind)?),
                    Err(SessionError::SessionInUse { .. }) => {
                        self.record_cleanup_failure(id, &kind, SESSION_OPEN_ELSEWHERE)?;
                    }
                    Err(error) => self.record_cleanup_failure(id, &kind, &error.to_string())?,
                },
            }
        }
        Ok(completed)
    }

    fn cleanup_guard(&self, id: SessionId, kind: &str) -> Result<CleanupGuard, SessionError> {
        let guard = self
            .connection
            .query_row(
                "SELECT \
                     EXISTS(SELECT 1 FROM session_tombstones \
                            WHERE session_id = job.session_id),\
                     EXISTS(SELECT 1 FROM sessions \
                            WHERE id = job.session_id AND trimmed_at IS NOT NULL \
                              AND trimmed_at >= updated_at) \
                 FROM cleanup_jobs AS job WHERE job.session_id = ?1 AND job.kind = ?2",
                params![id.as_bytes().as_slice(), kind],
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?;
        Ok(match guard {
            Some((true, _)) => CleanupGuard::Deleted,
            Some((false, true)) if !DELETION_ONLY_CLEANUP_KINDS.contains(&kind) => {
                CleanupGuard::Trimmed
            }
            Some((false, true)) => CleanupGuard::Stale,
            Some((false, false)) | None => CleanupGuard::Stale,
        })
    }

    /// Deletes one session's artifact directory for `kind`. The caller holds
    /// the session lease when the session still exists. Returns whether the
    /// job completed.
    fn run_cleanup_job(&mut self, id: SessionId, kind: &str) -> Result<bool, SessionError> {
        // Recreation takes the same artifact lock. It therefore cannot
        // publish a new generation between this guard check and the
        // filesystem deletion, while unrelated SQLite writers stay free.
        let _artifact_lock = match lock_session_artifacts(&self.state_dir) {
            Ok(lock) => lock,
            Err(error) => {
                self.record_cleanup_failure(id, kind, &error.to_string())?;
                return Ok(false);
            }
        };
        if matches!(self.cleanup_guard(id, kind)?, CleanupGuard::Stale) {
            self.remove_cleanup_job(id, kind)?;
            return Ok(false);
        }
        let cleanup = match kind {
            "archive" => remove_state_directory(
                &self.state_dir,
                &[super::SESSIONS_DIR, super::ARCHIVE_DIR],
                &id.to_string(),
            ),
            SESSION_AUTOMATIONS_CLEANUP => remove_state_directory(
                &self.state_dir,
                &[super::SESSIONS_DIR, &id.to_string()],
                crate::automation::SESSION_AUTOMATIONS_DIR,
            ),
            SESSION_SECRETS_CLEANUP => remove_state_directory(
                &self.state_dir,
                &[super::SESSIONS_DIR, &id.to_string()],
                crate::secrets::SESSION_SECRETS_DIR,
            ),
            CHANGE_RECORDS_CLEANUP => match &self.change_stores {
                Some(stores) => release_everywhere(stores.as_ref(), &self.state_dir, id),
                None => Err(io::Error::other(NO_CHANGE_STORES)),
            },
            _ => unreachable!("cleanup kind validated"),
        };
        match cleanup {
            Ok(()) => {
                self.remove_cleanup_job(id, kind)?;
                Ok(true)
            }
            Err(error) => {
                self.record_cleanup_failure(id, kind, &error.to_string())?;
                Ok(false)
            }
        }
    }

    fn remove_cleanup_job(&self, id: SessionId, kind: &str) -> Result<(), SessionError> {
        self.connection.execute(
            "DELETE FROM cleanup_jobs WHERE session_id = ?1 AND kind = ?2",
            params![id.as_bytes().as_slice(), kind],
        )?;
        Ok(())
    }

    fn record_cleanup_failure(
        &mut self,
        id: SessionId,
        kind: &str,
        error: &str,
    ) -> Result<(), SessionError> {
        self.connection.execute(
            "UPDATE cleanup_jobs SET attempts = attempts + 1, last_error = ?3, \
             next_attempt_ms = unixepoch('subsec') * 1000 + ?4 \
             WHERE session_id = ?1 AND kind = ?2",
            params![
                id.as_bytes().as_slice(),
                kind,
                error,
                CLEANUP_RETRY_DELAY_MS
            ],
        )?;
        Ok(())
    }

    fn save_full<M, U, T>(
        &mut self,
        session: &Session<M, U, T>,
        expected_write_version: Option<i64>,
        usage: &[LedgerEntry<'_>],
        journal: &[JournalEntry],
        computer: Option<(Vec<u8>, bool)>,
    ) -> Result<(SessionCursor, Result<(), SessionError>), SessionError>
    where
        M: Serialize,
        U: Serialize,
        T: Serialize,
    {
        let mut timing = WriteTiming::start(SAVE_FULL_OPERATION, Some(session.id));
        validate_scalars(session)?;
        let mut serialized = SerializedSession::new(session)?;
        timing.count(serialized.row_count(), serialized.logical_bytes);
        let base_write_version = session.base_write_version.load(Ordering::Acquire);
        let expected = expected_write_version
            .or_else(|| (base_write_version >= 0).then_some(base_write_version));
        let archive = expected
            .map(|expected| self.prepare_archive(session.id, session.messages.len(), expected))
            .transpose()?
            .flatten();
        timing.begin();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        timing.acquired();
        record_journal(&transaction, session.id, journal)?;
        let previous_root_bytes = serialized.root.bytes();
        serialized
            .root
            .fence_permissions(&transaction, session.id)?;
        serialized.logical_bytes =
            serialized.logical_bytes - previous_root_bytes + serialized.root.bytes();
        let unread_records = unread_record_texts(&transaction, session, &serialized.tool_outputs)?;
        let write_version = match expected {
            Some(expected) => {
                ensure_write_version(&transaction, session.id, expected)?;
                ensure_unread_rows_stored(&transaction, session)?;
                let unread_bytes = clear_children(&transaction, session)?;
                serialized.logical_bytes = serialized
                    .logical_bytes
                    .checked_add(unread_bytes)
                    .ok_or_else(|| SessionError::CorruptDatabaseValue {
                        field: "sessions.logical_bytes",
                        reason: "logical byte accounting overflow".into(),
                    })?;
                // The bounded recovery export is already durable under a
                // pending name. Final publication waits for commit.
                update_root(
                    &transaction,
                    &self.state_dir,
                    session,
                    &serialized,
                    expected,
                )?;
                expected + 1
            }
            None => {
                if !session.is_fully_read() {
                    return Err(SessionError::DeferredRows { id: session.id });
                }
                if is_tombstoned(&transaction, session.id)? {
                    return Err(StorageError::NotFound(session.id.to_string()).into());
                }
                let space = session.space;
                match insert_root(&transaction, &self.state_dir, session, space, &serialized) {
                    Ok(()) => {}
                    Err(SessionError::Sqlite(error))
                        if error.sqlite_error_code()
                            == Some(rusqlite::ErrorCode::ConstraintViolation) =>
                    {
                        return Err(SessionError::AlreadyExists { id: session.id });
                    }
                    Err(error) => return Err(error),
                }
                if let Some((scope, replicate)) = computer {
                    transaction.execute(
                        "INSERT INTO computer_history(session_id, scope, revision) VALUES (?1, ?2, ?3)",
                        params![session.id.as_bytes(), scope, replicate],
                    )?;
                }
                if let Some(forked) = &session.forked_outputs {
                    copy_saved_outputs(&transaction, forked.source, session.id, &forked.ids)?;
                }
                if let Some(forked) = &session.forked_tasks {
                    copy_background_tasks(
                        &transaction,
                        forked.source,
                        session.id,
                        &forked.records,
                    )?;
                }
                0
            }
        };
        insert_children(&transaction, session, &serialized, &unread_records)?;
        if let Some(archive) = &archive {
            register_archive(&transaction, archive)?;
        }
        let usage_written = insert_usage_riding(&transaction, usage)?;
        timing.committing();
        transaction.commit()?;
        drop(timing);
        if let Some(archive) = archive {
            self.publish_archive(archive);
        }
        session
            .base_write_version
            .store(write_version, Ordering::Release);
        session
            .write_version
            .store(write_version, Ordering::Release);
        let cursor = SessionCursor::new(
            session,
            write_version,
            serialized.logical_bytes,
            serialized.root_bytes(),
            serialized.task_spec_bytes(),
            RowDigests::new(session, &serialized.task_specs),
        );
        Ok((cursor, usage_written))
    }

    /// Appends what is new since `cursor` and replaces only what `targets`
    /// names, in one transaction under the same version check as a full save.
    fn save_changes<M, U, T>(
        &mut self,
        session: &Session<M, U, T>,
        cursor: &SessionCursor,
        targets: &RewriteTargets,
        usage: &[LedgerEntry<'_>],
        journal: &[JournalEntry],
    ) -> Result<(SessionCursor, Result<(), SessionError>), SessionError>
    where
        M: Serialize,
        U: Serialize,
        T: Serialize,
    {
        let operation = if targets.is_empty() {
            SAVE_DELTA_OPERATION
        } else {
            SAVE_TARGETED_OPERATION
        };
        ensure_unread_rows_saved(session, cursor)?;
        let mut timing = WriteTiming::start(operation, Some(session.id));
        validate_scalars(session)?;
        let mut root = SerializedRoot::new(session)?;
        let history_start = if targets.history {
            0
        } else {
            cursor.saved_history_count
        };
        let messages = prepare_history(&session.messages[history_start..])?;
        let tool_outputs = prepare_tool_outputs(session.tool_outputs.iter().filter(|(id, _)| {
            !cursor.saved_outputs.contains(id) || targets.tool_outputs.contains(*id)
        }))?;
        let mut subagent_messages = Vec::new();
        let mut subagent_starts = HashMap::new();
        for (id, values) in &session.subagent_messages {
            let saved = if targets.streams.contains(id) {
                0
            } else {
                cursor.saved_subagent_counts.get(id).copied().unwrap_or(0)
            };
            subagent_starts.insert(id.as_str(), saved);
            subagent_messages.push((id.clone(), prepare_stream(&values[saved..])?));
        }
        let task_specs = serialize_task_specs(&session.subagent_task_specs)?;
        let digests = RowDigests::new(session, &task_specs);
        let changed_streams = digests.changed_streams(&cursor.digests).collect::<Vec<_>>();
        let auxiliary_changed = digests.auxiliary_changed(&cursor.digests);
        let added_bytes = prepared_bytes(&messages, &tool_outputs, &subagent_messages);
        timing.count(
            prepared_rows(&messages, &tool_outputs, &subagent_messages),
            added_bytes,
        );
        let archive = if targets.history {
            self.prepare_archive(session.id, session.messages.len(), cursor.write_version)?
        } else {
            None
        };
        timing.begin();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        timing.acquired();
        record_journal(&transaction, session.id, journal)?;
        root.fence_permissions(&transaction, session.id)?;
        if !session.is_fully_read() {
            ensure_write_version(&transaction, session.id, cursor.write_version)?;
        }
        let unread_records = unread_record_texts(&transaction, session, &tool_outputs)?;
        let removed_bytes = if targets.is_empty() {
            0
        } else {
            ensure_write_version(&transaction, session.id, cursor.write_version)?;
            delete_targets(&transaction, session, targets)?
        };
        let logical_bytes = cursor
            .logical_bytes
            .checked_sub(cursor.root_bytes + cursor.task_spec_bytes)
            .and_then(|bytes| bytes.checked_sub(removed_bytes))
            .and_then(|bytes| bytes.checked_add(root.bytes()))
            .and_then(|bytes| bytes.checked_add(task_specs.values().map(String::len).sum()))
            .and_then(|bytes| bytes.checked_add(added_bytes))
            .ok_or_else(|| SessionError::CorruptDatabaseValue {
                field: "sessions.logical_bytes",
                reason: "logical byte accounting overflow".into(),
            })?;
        update_root_values(
            &transaction,
            &self.state_dir,
            session,
            &root,
            logical_bytes,
            cursor.write_version,
        )?;
        for (offset, payload) in messages.iter().enumerate() {
            insert_history(&transaction, session.id, history_start + offset, payload)?;
        }
        for (id, payload) in &tool_outputs {
            insert_tool_output(&transaction, session, id, payload, &unread_records)?;
        }
        upsert_streams(&transaction, session.id, changed_streams, &task_specs)?;
        delete_turn_totals(
            &transaction,
            session.id,
            digests.dropped_turns(&cursor.digests),
        )?;
        crate::efficiency::mark_rewound(
            &transaction,
            session.id,
            digests.dropped_turns(&cursor.digests),
            now_millis(),
        )?;
        upsert_turn_totals(
            &transaction,
            session.id,
            digests.changed_turns(&cursor.digests),
        )?;
        for (id, stream) in &subagent_messages {
            let start = subagent_starts[id.as_str()];
            for (offset, payload) in stream.payloads.iter().enumerate() {
                insert_subagent_history(&transaction, session.id, id, start + offset, payload)?;
            }
            if !stream.payloads.is_empty()
                || !cursor.saved_subagent_counts.contains_key(id)
                || targets.streams.contains(id)
            {
                let total = start + stream.payloads.len();
                let facts = stream.facts.as_ref();
                write_stream_facts(&transaction, session.id, id, start, facts, total)?;
            }
        }
        if auxiliary_changed {
            replace_auxiliary(&transaction, session)?;
        }
        if let Some(archive) = &archive {
            register_archive(&transaction, archive)?;
        }
        let usage_written = insert_usage_riding(&transaction, usage)?;
        timing.committing();
        transaction.commit()?;
        drop(timing);
        if let Some(archive) = archive {
            self.publish_archive(archive);
        }
        let write_version = cursor.write_version + 1;
        session
            .base_write_version
            .store(write_version, Ordering::Release);
        session
            .write_version
            .store(write_version, Ordering::Release);
        let cursor = SessionCursor::new(
            session,
            write_version,
            logical_bytes,
            root.bytes(),
            task_specs.values().map(String::len).sum(),
            digests,
        );
        Ok((cursor, usage_written))
    }

    /// The archive's row committed with the rewrite, so its pending file is
    /// now the final export; a failure here leaves it to reconciliation.
    fn publish_archive(&mut self, mut archive: PreparedArchive) {
        archive.cleanup_on_drop = false;
        let session_id = archive.session_id;
        if let Err(error) = self.finalize_registered_archive(session_id, &archive.pending_name) {
            warn!(%error, %session_id, "archive publication deferred to startup reconciliation");
        } else if let Err(error) = self.reconcile_pending_archives() {
            warn!(%error, %session_id, "later pending archives remain for reconciliation");
        }
    }

    fn prepare_archive(
        &self,
        id: SessionId,
        new_count: usize,
        expected_write_version: i64,
    ) -> Result<Option<PreparedArchive>, SessionError> {
        let root = root_on(&self.connection, id)?;
        if root.write_version != expected_write_version {
            return Err(SessionError::ConcurrentSessionWriter {
                id,
                expected: expected_write_version,
                actual: root.write_version,
            });
        }
        if root.history_item_count <= new_count {
            return Ok(None);
        }
        let (session, _) = self.load_with_cursor::<Value, Value, Value>(id)?;
        let archive_dir = archive_directory(&self.state_dir, id, true)?
            .expect("create=true returns an archive directory");
        let pending_name = format!(
            ".pending-{expected_write_version}-{}.jsonl",
            SessionId::generate()
        );
        let pending_path = archive_dir.join(&pending_name);
        let mut file = NamedTempFile::new_in(&archive_dir).map_err(StorageError::from)?;
        super::write_full_session(file.as_file_mut(), &session)?;
        file.as_file().sync_data().map_err(StorageError::from)?;
        let bytes = file.as_file().metadata().map_err(StorageError::from)?.len();
        if bytes > super::ARCHIVE_MAX_BYTES {
            warn!(session_id = %id, bytes, "session archive exceeds byte budget; skipping");
            return Ok(None);
        }
        file.persist_noclobber(&pending_path)
            .map_err(|error| StorageError::from(error.error))?;
        crate::sync_parent_dir_durable(&pending_path)?;
        Ok(Some(PreparedArchive {
            session_id: id,
            expected_write_version,
            pending_name,
            pending_path,
            bytes,
            cleanup_on_drop: true,
        }))
    }

    fn reconcile_pending_archives(&mut self) -> Result<(), SessionError> {
        let registered = {
            let mut statement = self.connection.prepare(
                "SELECT session_id, pending_name FROM pending_archives \
                 ORDER BY session_id, expected_write_version, pending_name",
            )?;
            let mut rows = statement.query([])?;
            let mut registered = Vec::new();
            while let Some(row) = rows.next()? {
                registered.push((id_from_row(row, 0)?, row.get::<_, String>(1)?));
            }
            registered
        };
        for (id, pending_name) in registered {
            if let Err(error) = self.finalize_registered_archive(id, &pending_name) {
                warn!(%error, session_id = %id, "pending session archive remains for retry");
            }
        }
        let registered = {
            let mut statement = self
                .connection
                .prepare("SELECT session_id, pending_name FROM pending_archives")?;
            let mut rows = statement.query([])?;
            let mut registered = HashSet::new();
            while let Some(row) = rows.next()? {
                let session: SessionId = id_from_row(row, 0)?;
                registered.insert((session, row.get::<_, String>(1)?));
            }
            registered
        };
        let Some(root) = archive_root(&self.state_dir, false)? else {
            return Ok(());
        };
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(StorageError::from(error).into()),
        };
        for session_entry in entries {
            let session_entry = session_entry.map_err(StorageError::from)?;
            if !session_entry
                .file_type()
                .map_err(StorageError::from)?
                .is_dir()
            {
                continue;
            }
            let Some(id) = session_entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok())
            else {
                continue;
            };
            let files = match fs::read_dir(session_entry.path()) {
                Ok(files) => files,
                Err(error) => {
                    warn!(%error, session_id = %id, "cannot inspect pending session archives");
                    continue;
                }
            };
            for file in files.flatten() {
                let name = file.file_name();
                if is_pending_archive(&name)
                    && !registered.contains(&(id, name.to_string_lossy().into_owned()))
                    && pending_archive_is_stale(&file.path())
                {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
        Ok(())
    }

    fn finalize_registered_archive(
        &mut self,
        id: SessionId,
        pending_name: &str,
    ) -> Result<(), SessionError> {
        let _artifact_lock = lock_session_artifacts(&self.state_dir)?;
        let pending = self
            .connection
            .query_row(
                "SELECT expected_write_version, byte_count FROM pending_archives \
                 WHERE session_id = ?1 AND pending_name = ?2",
                params![id.as_bytes().as_slice(), pending_name],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        let Some((expected_write_version, bytes)) = pending else {
            return Ok(());
        };
        let lower_pending = self
            .connection
            .query_row(
                "SELECT 1 FROM pending_archives \
                 WHERE session_id = ?1 AND expected_write_version < ?2 LIMIT 1",
                params![id.as_bytes().as_slice(), expected_write_version],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if lower_pending {
            return Ok(());
        }
        let bytes = from_i64(bytes, "pending archive bytes")?;
        let Some(archive_dir) = archive_directory(&self.state_dir, id, false)? else {
            self.connection.execute(
                "DELETE FROM pending_archives WHERE session_id = ?1 AND pending_name = ?2",
                params![id.as_bytes().as_slice(), pending_name],
            )?;
            return Ok(());
        };
        // Filesystem retention can be slow. The artifact lock preserves archive
        // publication order without extending SQLite's global write lock.
        let pending_path = archive_dir.join(pending_name);
        match fs::symlink_metadata(&pending_path) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                let existing = super::archives_newest_first(&archive_dir);
                super::prune_archives(existing, bytes).map_err(StorageError::from)?;
                let existing = super::archives_newest_first(&archive_dir);
                let next = existing.first().map_or(0, |archive| archive.seq) + 1;
                let path = archive_dir.join(format!("{next}.jsonl"));
                crate::durable_rename(&pending_path, &path).map_err(StorageError::from)?;
                crate::sync_parent_dir_durable(&path)?;
            }
            Ok(_) => {
                return Err(StorageError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing archive publication through {}",
                        pending_path.display()
                    ),
                ))
                .into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StorageError::from(error).into()),
        }
        super::prune_archives_to_budget(super::archives_newest_first(&archive_dir))
            .map_err(StorageError::from)?;
        self.connection.execute(
            "DELETE FROM pending_archives WHERE session_id = ?1 AND pending_name = ?2",
            params![id.as_bytes().as_slice(), pending_name],
        )?;
        Ok(())
    }
}

impl Drop for PreparedArchive {
    fn drop(&mut self) {
        if self.cleanup_on_drop && fs::remove_file(&self.pending_path).is_ok() {
            crate::sync_parent_dir(&self.pending_path);
        }
    }
}

fn history_record_identity(payload: &Value) -> Option<(ItemId, u64)> {
    let text = payload.get("id")?.as_str()?;
    if text.len() > MAX_HISTORY_ID_BYTES {
        return None;
    }
    let id = text.parse::<ItemId>().ok()?;
    Some((id, id.created_ms()?))
}

fn invalid_permission_repair() -> SessionError {
    SessionError::CorruptDatabaseValue {
        field: "permission reviews",
        reason: INVALID_PERMISSION_REPAIR.into(),
    }
}

fn raw_permission_snapshot_on(
    connection: &Connection,
) -> Result<RawPermissionSnapshot, SessionError> {
    let persistent: Option<String> = connection
        .query_row(
            "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
            params![STATE_SCOPE_GLOBAL, PERMISSION_RULES_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let mut bytes = persistent.as_ref().map_or(0, String::len);
    validate_len(
        "permission snapshot bytes",
        bytes,
        PERMISSION_SNAPSHOT_BYTES,
    )?;
    let mut sessions = Vec::new();
    let mut statement =
        connection.prepare("SELECT id, write_version, cwd, metadata FROM sessions ORDER BY id")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        validate_len(
            "permission snapshot sessions",
            sessions.len() + 1,
            PERMISSION_SNAPSHOT_SESSIONS,
        )?;
        let metadata: String = row.get(3)?;
        let cwd: String = row.get(2)?;
        bytes = bytes
            .saturating_add(metadata.len())
            .saturating_add(cwd.len());
        validate_len(
            "permission snapshot bytes",
            bytes,
            PERMISSION_SNAPSHOT_BYTES,
        )?;
        sessions.push(RawPermissionSession {
            id: id_from_row(row, 0)?,
            write_version: row.get(1)?,
            cwd,
            metadata,
        });
    }
    Ok(RawPermissionSnapshot {
        persistent,
        sessions,
    })
}

fn validate_permission_replacement(
    expected: &RawPermissionSnapshot,
    replacement: &RawPermissionSnapshot,
) -> Result<(), SessionError> {
    let parse = |text: &str| -> Result<Value, SessionError> {
        serde_json::from_str(text).map_err(|_| invalid_permission_repair())
    };
    match (&expected.persistent, &replacement.persistent) {
        (Some(before), Some(after)) => {
            validate_len("permission rules", after.len(), MAX_PAYLOAD_BYTES)?;
            validate_review_only_change(&parse(before)?, &parse(after)?, true)
                .map_err(|_| invalid_permission_repair())?;
        }
        (None, None) => {}
        _ => return Err(invalid_permission_repair()),
    }
    if expected.sessions.len() != replacement.sessions.len() {
        return Err(invalid_permission_repair());
    }
    for (before, after) in expected.sessions.iter().zip(&replacement.sessions) {
        if before.id != after.id
            || before.cwd != after.cwd
            || before.write_version != after.write_version
        {
            return Err(invalid_permission_repair());
        }
        validate_len("metadata", after.metadata.len(), MAX_METADATA_BYTES)?;
        let mut before = parse(&before.metadata)?;
        let mut after = parse(&after.metadata)?;
        let before_rules = before
            .as_object_mut()
            .ok_or_else(invalid_permission_repair)?
            .remove(PERMISSION_METADATA_KEY);
        let after_rules = after
            .as_object_mut()
            .ok_or_else(invalid_permission_repair)?
            .remove(PERMISSION_METADATA_KEY);
        if before != after {
            return Err(invalid_permission_repair());
        }
        match (before_rules, after_rules) {
            (Some(before), Some(after)) => validate_review_only_change(&before, &after, false)
                .map_err(|_| invalid_permission_repair())?,
            (None, None) => {}
            _ => return Err(invalid_permission_repair()),
        }
    }
    Ok(())
}

fn validate_relocation_paths(source: Option<&str>, destination: &str) -> Result<(), SessionError> {
    validate_len("destination cwd", destination.len(), MAX_PATH_BYTES)?;
    if !Path::new(destination).is_absolute() || destination.contains('\0') {
        return Err(SessionError::InvalidRelocationDestination);
    }
    if let Some(source) = source {
        validate_len("source cwd", source.len(), MAX_PATH_BYTES)?;
        if !Path::new(source).is_absolute() || source.contains('\0') {
            return Err(SessionError::InvalidRelocationSource);
        }
    }
    Ok(())
}

fn relocate_project_usage_on(
    transaction: &Transaction<'_>,
    source: &str,
    destination: &str,
) -> Result<ProjectUsageRelocation, SessionError> {
    if source == destination {
        return Ok(ProjectUsageRelocation::default());
    }
    let buckets_merged: i64 = transaction.query_row(
        "SELECT count(*) FROM usage_ledger AS source JOIN usage_ledger AS destination \
         USING (bucket_start, provider, provider_account, model, purpose, ephemeral, subscription) \
         WHERE source.cwd = ?1 AND destination.cwd = ?2",
        params![source, destination],
        |row| row.get(0),
    )?;
    let place = usage_place::place(destination);
    let buckets_moved = transaction.execute(
        "INSERT INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, purpose, \
             ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, \
             cost, priced_turns, unpriced_turns, project, worktree) \
         SELECT bucket_start, provider, provider_account, model, ?2, purpose, ephemeral, subscription, \
             input_tokens, output_tokens, cache_creation, cache_read, cost, priced_turns, \
             unpriced_turns, ?3, ?4 \
         FROM usage_ledger WHERE cwd = ?1 \
         ON CONFLICT(bucket_start, provider, provider_account, model, cwd, purpose, ephemeral, \
             subscription) \
         DO UPDATE SET \
             input_tokens = input_tokens + excluded.input_tokens, \
             output_tokens = output_tokens + excluded.output_tokens, \
             cache_creation = cache_creation + excluded.cache_creation, \
             cache_read = cache_read + excluded.cache_read, \
             cost = cost + excluded.cost, \
             priced_turns = priced_turns + excluded.priced_turns, \
             unpriced_turns = unpriced_turns + excluded.unpriced_turns",
        params![source, destination, place.project, place.worktree],
    )?;
    transaction.execute("DELETE FROM usage_ledger WHERE cwd = ?1", params![source])?;
    // Tool history is keyed by the same cwd, so leaving it behind would move a
    // project's spend while its activity stayed with the old path.
    let tool_buckets_merged: i64 = transaction.query_row(
        // Aliased `from`/`into` rather than `source`/`destination`, because
        // `source` is also one of the joined columns.
        "SELECT count(*) FROM tool_ledger AS from_cwd JOIN tool_ledger AS into_cwd \
         USING (bucket_start, tool, source, outcome) \
         WHERE from_cwd.cwd = ?1 AND into_cwd.cwd = ?2",
        params![source, destination],
        |row| row.get(0),
    )?;
    // Read, clear, then merge back under the new path. A histogram cannot be
    // folded in SQL, and clearing first keeps a move onto the same path from
    // counting its own rows twice.
    let mut moving = Vec::new();
    {
        let mut statement = transaction.prepare(&format!(
            "SELECT {TOOL_BUCKET_COLUMNS} FROM tool_ledger WHERE cwd = ?1"
        ))?;
        let mut rows = statement.query(params![source])?;
        while let Some(row) = rows.next()? {
            moving.push(tool_bucket_from_row(row)?);
        }
    }
    transaction.execute("DELETE FROM tool_ledger WHERE cwd = ?1", params![source])?;
    for bucket in &moving {
        merge_tool_bucket(
            transaction,
            &ToolLedgerEntry {
                bucket_start: bucket.bucket_start,
                tool: &bucket.tool,
                source: &bucket.source,
                cwd: destination,
                outcome: bucket.outcome,
                calls: bucket.calls,
                duration_ms: bucket.duration_ms,
                tokens: bucket.tokens,
                latency: &bucket.latency,
            },
        )?;
    }
    transaction.execute(
        "UPDATE cache_warm_episodes SET cwd = ?2, project = ?3, worktree = ?4 WHERE cwd = ?1",
        params![source, destination, place.project, place.worktree],
    )?;
    let tool_buckets_moved = moving.len();
    Ok(ProjectUsageRelocation {
        buckets_moved,
        buckets_merged: from_i64_usize(buckets_merged, "usage_ledger collisions")?,
        tool_buckets_moved,
        tool_buckets_merged: from_i64_usize(tool_buckets_merged, "tool_ledger collisions")?,
    })
}

fn local_session_locations_on(
    connection: &Connection,
    cwd: Option<&str>,
) -> Result<Vec<SessionLocation>, SessionError> {
    let mut statement = connection.prepare(LOCAL_SESSION_LOCATIONS_QUERY)?;
    let mut rows = statement.query(params![cwd])?;
    let mut locations = Vec::new();
    while let Some(row) = rows.next()? {
        locations.push(session_location_from_row(row)?);
    }
    Ok(locations)
}

fn session_location_from_row(row: &rusqlite::Row<'_>) -> Result<SessionLocation, SessionError> {
    Ok(SessionLocation {
        id: id_from_row(row, 0)?,
        title: row.get(1)?,
        cwd: row.get(2)?,
        updated_at: from_i64(row.get(3)?, "sessions.updated_at")?,
        write_version: row.get(4)?,
    })
}

/// How much of a session a read hydrates.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hydration {
    /// Everything, within the eager load budget, which a session that runs
    /// again and saves needs.
    Everything { limit: usize },
    /// Everything but the tool outputs and subagent histories, which the
    /// session holds as stored and unread. No budget: like
    /// [`Hydration::Conversation`] it reads the conversation alone, while the
    /// stored size counts mostly the rows it leaves.
    Deferred,
    /// The conversation and what the session records about it, without its
    /// tool outputs or its subagents' conversations, which a reader asks for
    /// by call.
    Conversation,
}

fn load_on<M, U, T>(
    connection: &Connection,
    id: SessionId,
    limit: usize,
) -> Result<(Session<M, U, T>, SessionCursor), SessionError>
where
    M: DeserializeOwned + Send,
    U: DeserializeOwned + Default + Send,
    T: DeserializeOwned + Send,
{
    let Hydrated {
        session,
        write_version,
        logical_bytes,
        scalar_bytes,
        stored_task_specs,
        unreadable_tool_ids,
    } = hydrate_on(connection, id, Hydration::Everything { limit })?;
    let mut cursor = SessionCursor::new(
        &session,
        write_version,
        logical_bytes,
        scalar_bytes,
        stored_task_specs.values().map(String::len).sum(),
        RowDigests::new(&session, &stored_task_specs),
    );
    // The session no longer holds these, so the next save cannot be a delta:
    // the full rewrite it takes instead drops their rows and their count.
    cursor.saved_outputs.read.extend(unreadable_tool_ids);
    Ok((session, cursor))
}

/// [`load_on`] reading in only the rows `wanted` names, asked again after
/// each read until it names nothing left unread. The cursor counts every
/// stored row, so a save keeps the unread ones.
fn selective_on<M, U, T>(
    connection: &Connection,
    id: SessionId,
    wanted: impl Fn(&Session<M, U, T>) -> SessionRows,
) -> Result<(Session<M, U, T>, SessionCursor), SessionError>
where
    M: DeserializeOwned + Send,
    U: DeserializeOwned + Default + Send,
    T: DeserializeOwned + Send,
{
    projecting_on::<M, U, T, StreamFacts>(connection, id, |session, _| ProjectedRows {
        rows: wanted(session),
        projected: Vec::new(),
    })
    .map(|projected| (projected.session, projected.cursor))
}

/// A session a projecting load read and its cursor, with what the load knows
/// of the streams it left unread.
pub struct Projected<M, U, T, E> {
    pub session: Session<M, U, T>,
    pub cursor: SessionCursor,
    /// The projections of the unread streams the load was asked for.
    pub projections: HashMap<String, E>,
    /// The stored facts of every other stream the session holds unread, where
    /// the record keeps them.
    pub facts: HashMap<String, StreamFacts>,
    /// Whether the record lacks the facts of an unread stream written before
    /// it kept them, which [`SessionDatabase::backfill_projections`] fills in.
    pub unfilled: bool,
}

/// [`Projected`] and what a reader shows of the calls it names.
type ProjectedShown<M, U, T, E> = (Projected<M, U, T, E>, ShownOutputs<T>);

/// [`selective_on`] that also projects the unread streams `wanted` names,
/// each once, asking again until it names nothing left to read or project.
/// A stream's projection comes from the facts stored beside it, or from
/// decoding its items where the record keeps none that cover them all.
fn projecting_on<M, U, T, E>(
    connection: &Connection,
    id: SessionId,
    wanted: impl Fn(&Session<M, U, T>, &HashMap<String, E>) -> ProjectedRows,
) -> Result<Projected<M, U, T, E>, SessionError>
where
    M: DeserializeOwned + Send,
    U: DeserializeOwned + Default + Send,
    T: DeserializeOwned + Send,
    E: From<StreamFacts>,
{
    let Hydrated {
        mut session,
        write_version,
        logical_bytes,
        scalar_bytes,
        stored_task_specs,
        ..
    } = hydrate_on(connection, id, Hydration::Deferred)?;
    let mut facts = query_stream_facts(connection, id, &session.deferred.streams)?;
    let unfilled = facts.len() != session.deferred.streams.len();
    let mut projections = HashMap::new();
    loop {
        let ProjectedRows { rows, projected } = wanted(&session, &projections);
        let read = hydrate_rows_on(connection, &mut session, &rows)?;
        let projected: Vec<String> = projected
            .into_iter()
            .filter(|stream| {
                session.deferred.streams.contains_key(stream) && !projections.contains_key(stream)
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let projecting = !projected.is_empty();
        let (stored, missing): (Vec<String>, Vec<String>) = projected
            .into_iter()
            .partition(|stream| facts.contains_key(stream));
        for stream in stored {
            if let Some(stored_facts) = facts.remove(&stream) {
                projections.insert(stream, E::from(stored_facts));
            }
        }
        for (stream, length, decoded) in decode_stream_facts(connection, session.id, &missing)? {
            if session.deferred.streams.get(&stream) != Some(&length) {
                return Err(SessionError::StaleUnreadRows { id: session.id });
            }
            projections.insert(stream, E::from(decoded));
        }
        if !read && !projecting {
            break;
        }
    }
    let mut cursor = SessionCursor::new(
        &session,
        write_version,
        logical_bytes,
        scalar_bytes,
        stored_task_specs.values().map(String::len).sum(),
        RowDigests::new(&session, &stored_task_specs),
    );
    cursor
        .saved_outputs
        .read
        .extend(session.unreadable_tool_outputs.iter().cloned());
    facts.retain(|stream, _| session.deferred.streams.contains_key(stream));
    Ok(Projected {
        session,
        cursor,
        projections,
        facts,
        unfilled,
    })
}

/// The ids in `unread` of `call` and of the calls nested in it.
fn calls_of<'a>(unread: &'a BTreeSet<String>, call: &str) -> impl Iterator<Item = &'a String> {
    unread.get(call).into_iter().chain(
        unread.range(format!("{call}{NESTED_CALL_SEPARATOR}")..format!("{call}{NESTED_CALL_END}")),
    )
}

/// Whether `rows` names anything `session` holds unread.
fn names_unread<M, U, T>(session: &Session<M, U, T>, rows: &SessionRows) -> bool {
    let deferred = &session.deferred;
    if session.is_fully_read() {
        return false;
    }
    rows.calls.iter().any(|call| {
        calls_of(&deferred.tool_outputs, call).next().is_some()
            || calls_of(&deferred.records, call).next().is_some()
    }) || rows
        .streams
        .iter()
        .any(|stream| deferred.streams.contains_key(stream))
}

/// Reads in the unread rows `rows` names, answering whether there were any.
/// Refuses rows the record no longer stores as `session` found them.
fn hydrate_rows_on<M, U, T>(
    connection: &Connection,
    session: &mut Session<M, U, T>,
    rows: &SessionRows,
) -> Result<bool, SessionError>
where
    M: DeserializeOwned + Send,
    T: DeserializeOwned + Send,
{
    let deferred = &session.deferred;
    let calls: Vec<String> = rows
        .calls
        .iter()
        .filter(|call| calls_of(&deferred.tool_outputs, call).next().is_some())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let record_ids: Vec<String> = rows
        .calls
        .iter()
        .flat_map(|call| calls_of(&deferred.records, call))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let streams: Vec<String> = rows
        .streams
        .iter()
        .filter(|stream| deferred.streams.contains_key(*stream))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if calls.is_empty() && record_ids.is_empty() && streams.is_empty() {
        return Ok(false);
    }
    let outputs = query_tool_outputs_of::<T>(connection, session.id, &calls)?;
    session.adopt_outputs(outputs.readable, outputs.unreadable, outputs.records);
    if calls.iter().any(|call| {
        calls_of(&session.deferred.tool_outputs, call)
            .next()
            .is_some()
    }) {
        return Err(SessionError::StaleUnreadRows { id: session.id });
    }
    read_unread_records(connection, session, &record_ids)?;
    adopt_streams(
        session,
        query_stream_histories::<M>(connection, session.id, &streams)?,
    )?;
    Ok(true)
}

/// Reads in the stored records of `tool_ids`, outputs `session` replaced
/// while unread, where this build can read them.
fn read_unread_records<M, U, T>(
    connection: &Connection,
    session: &mut Session<M, U, T>,
    tool_ids: &[String],
) -> Result<(), SessionError> {
    let texts = stored_record_texts(connection, session.id, tool_ids)?;
    if texts.len() != tool_ids.len() {
        return Err(SessionError::StaleUnreadRows { id: session.id });
    }
    let mut records = HashMap::new();
    for (tool_id, text) in texts {
        let Some(text) = text else {
            continue;
        };
        match serde_json::from_str(&text) {
            Ok(record) => {
                records.insert(tool_id, record);
            }
            Err(error) => {
                warn!(session_id = %session.id, tool_id, %error, "reading a tool call without the record this build cannot read");
            }
        }
    }
    session.adopt_records(tool_ids, records);
    Ok(())
}

/// The stored records of the `outputs` a save writes that `session` replaced
/// while unread, read before the save deletes their rows.
fn unread_record_texts<M, U, T>(
    connection: &Connection,
    session: &Session<M, U, T>,
    outputs: &[(String, PreparedPayload)],
) -> Result<HashMap<String, String>, SessionError> {
    if session.deferred.records.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(stored_record_texts(
        connection,
        session.id,
        outputs
            .iter()
            .map(|(id, _)| id)
            .filter(|id| session.deferred.records.contains(*id)),
    )?
    .into_iter()
    .filter_map(|(tool_id, text)| Some((tool_id, text?)))
    .collect())
}

/// The stored record text of each of `tool_ids` whose output is stored, if
/// it has one.
fn stored_record_texts<'a>(
    connection: &Connection,
    session_id: SessionId,
    tool_ids: impl IntoIterator<Item = &'a String>,
) -> Result<HashMap<String, Option<String>>, SessionError> {
    let mut statement = connection
        .prepare_cached("SELECT record FROM tool_outputs WHERE session_id = ?1 AND tool_id = ?2")?;
    let mut records = HashMap::new();
    for tool_id in tool_ids {
        let record: Option<Option<String>> = statement
            .query_row(params![session_id.as_bytes().as_slice(), tool_id], |row| {
                row.get(0)
            })
            .optional()?;
        if let Some(record) = record {
            records.insert(tool_id.clone(), record);
        }
    }
    Ok(records)
}

/// Reads in `histories`, each of a stream `session` holds unread, refusing
/// one that no longer holds the items the load counted.
fn adopt_streams<M, U, T>(
    session: &mut Session<M, U, T>,
    histories: impl IntoIterator<Item = (String, Vec<M>)>,
) -> Result<(), SessionError> {
    for (stream, items) in histories {
        let Some(&expected) = session.deferred.streams.get(&stream) else {
            continue;
        };
        if items.len() != expected {
            return Err(SessionError::StaleUnreadRows { id: session.id });
        }
        session.adopt_stream(stream, items);
    }
    Ok(())
}

fn shown_on<M, U, T>(
    connection: &Connection,
    id: SessionId,
    shown: impl FnOnce(&Session<M, U, T>) -> Vec<String>,
) -> Result<Session<M, U, T>, SessionError>
where
    M: DeserializeOwned + Send,
    U: DeserializeOwned + Default + Send,
    T: DeserializeOwned + Send,
{
    let Hydrated { mut session, .. } = hydrate_on(connection, id, Hydration::Conversation)?;
    let calls = shown(&session);
    let outputs = query_tool_outputs_of::<T>(connection, id, &calls)?;
    session.tool_outputs = outputs
        .readable
        .into_iter()
        .map(|(tool_id, output)| (tool_id, Arc::new(output)))
        .collect();
    session.tool_records = outputs.records;
    Ok(session)
}

/// The outputs and records of the calls a reader shows, as [`SessionDatabase::load_shown`]
/// holds them.
#[derive(Debug)]
pub struct ShownOutputs<T> {
    pub outputs: HashMap<String, Arc<T>>,
    pub records: HashMap<String, ToolCallRecord>,
}

/// What [`shown_on`] holds of the calls `calls` names, and of the calls nested in them, taken
/// from `session` where it holds them read in and read where it holds them unread.
fn shown_outputs_on<M, U, T>(
    connection: &Connection,
    session: &Session<M, U, T>,
    calls: &[String],
) -> Result<ShownOutputs<T>, SessionError>
where
    T: DeserializeOwned + Send,
{
    let unread: Vec<String> = calls
        .iter()
        .filter(|call| {
            calls_of(&session.deferred.tool_outputs, call)
                .next()
                .is_some()
        })
        .cloned()
        .collect();
    let read = query_tool_outputs_of::<T>(connection, session.id, &unread)?;
    let named: HashSet<&str> = calls.iter().map(String::as_str).collect();
    let mut outputs: HashMap<String, Arc<T>> = session
        .tool_outputs
        .iter()
        .filter(|(tool_id, _)| names_call(&named, tool_id))
        .map(|(tool_id, output)| (tool_id.clone(), Arc::clone(output)))
        .collect();
    outputs.extend(
        read.readable
            .into_iter()
            .map(|(tool_id, output)| (tool_id, Arc::new(output))),
    );
    let mut records: HashMap<String, ToolCallRecord> = session
        .tool_records
        .iter()
        .filter(|(tool_id, _)| names_call(&named, tool_id))
        .map(|(tool_id, record)| (tool_id.clone(), record.clone()))
        .collect();
    records.extend(read.records);
    Ok(ShownOutputs { outputs, records })
}

/// Whether `tool_id` is one of `calls` or nested in one, as [`CALL_OUTPUTS_QUERY`] matches it.
fn names_call(calls: &HashSet<&str>, tool_id: &str) -> bool {
    calls.contains(tool_id)
        || tool_id
            .match_indices(NESTED_CALL_SEPARATOR)
            .any(|(at, separator)| {
                at + separator.len() < tool_id.len() && calls.contains(&tool_id[..at])
            })
}

struct Hydrated<M, U, T> {
    session: Session<M, U, T>,
    write_version: i64,
    logical_bytes: usize,
    /// The bytes of the session's own row the cursor counts.
    scalar_bytes: usize,
    stored_task_specs: HashMap<String, String>,
    unreadable_tool_ids: Vec<String>,
}

fn hydrate_on<M, U, T>(
    connection: &Connection,
    id: SessionId,
    hydration: Hydration,
) -> Result<Hydrated<M, U, T>, SessionError>
where
    M: DeserializeOwned + Send,
    U: DeserializeOwned + Default + Send,
    T: DeserializeOwned + Send,
{
    let root = root_on(connection, id)?;
    if root.format_version != SESSION_VERSION {
        return Err(SessionError::VersionMismatch {
            found: root.format_version,
            expected: SESSION_VERSION,
        });
    }
    let everything = matches!(hydration, Hydration::Everything { .. });
    let deferring = matches!(hydration, Hydration::Deferred);
    let scalar_bytes = root.token_usage.len() + root.metadata.len() + root.workspace_binding.len();
    if let Hydration::Everything { limit } = hydration
        && root.logical_bytes > limit
    {
        return Err(SessionError::LoadBudgetExceeded {
            id,
            logical_bytes: root.logical_bytes,
            maximum: limit,
        });
    }
    // Ordinals are authoritative in storage; provider-owned graph IDs remain
    // inside opaque JSON and application graph validation remains authoritative.
    // The root byte budget bounds a full hydration until keyset paging lands.
    let messages = query_json_rows::<M>(
        connection,
        "SELECT payload FROM main_history_items WHERE session_id = ?1 ORDER BY ordinal",
        id,
    )?;
    let StoredToolOutputs {
        readable: tool_outputs,
        unreadable: unreadable_tool_ids,
        records: tool_records,
    } = if everything {
        query_tool_outputs::<T>(connection, id)?
    } else {
        StoredToolOutputs {
            readable: Vec::new(),
            unreadable: Vec::new(),
            records: HashMap::new(),
        }
    };
    let tool_outputs = tool_outputs
        .into_iter()
        .map(|(key, value)| (key, Arc::new(value)))
        .collect::<HashMap<_, _>>();
    let mut deferred = Deferred::default();
    if deferring {
        deferred.tool_outputs = query_keys(
            connection,
            "SELECT tool_id FROM tool_outputs WHERE session_id = ?1",
            id,
        )?;
        deferred.streams = query_stream_lengths(connection, id)?;
    }
    let mut subagent_task_specs = HashMap::new();
    let mut stored_task_specs = HashMap::new();
    let mut stream_ids = Vec::new();
    {
        let mut statement = connection.prepare(
            "SELECT subagent_id, task_spec FROM subagent_streams \
             WHERE session_id = ?1 ORDER BY subagent_id",
        )?;
        let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
        while let Some(row) = rows.next()? {
            let subagent_id: String = row.get(0)?;
            let task_spec: Option<String> = row.get(1)?;
            if let Some(task_spec) = task_spec {
                subagent_task_specs.insert(
                    subagent_id.clone(),
                    deserialize_json(&task_spec, "subagent task spec")?,
                );
                stored_task_specs.insert(subagent_id.clone(), task_spec);
            }
            stream_ids.push(subagent_id);
        }
    }
    // A stream with no history items still has a row, which is what keeps a
    // completed or resumable empty subagent, so the map is built from the
    // stream list rather than from the histories the payload query returned.
    let mut histories = if everything {
        query_subagent_histories::<M>(connection, id)?
    } else {
        HashMap::new()
    };
    let subagent_messages: HashMap<_, _> = stream_ids
        .into_iter()
        .filter(|stream| !deferred.streams.contains_key(stream))
        .map(|stream| {
            let items = histories.remove(&stream).unwrap_or_default();
            (stream, Arc::new(items))
        })
        .collect();
    let subagents = query_subagents(connection, id)?;
    let usage_by_model = query_usage(connection, &MODEL_USAGE, id)?;
    let usage_by_purpose = query_usage(connection, &PURPOSE_USAGE, id)?;
    let tool_usage = query_tool_usage(connection, id)?;
    let uses = query_uses(connection, id)?;
    let (turn_totals, subagent_turn_totals) = query_turn_totals(connection, id)?;
    let subagent_item_count = subagent_messages
        .values()
        .map(|items| items.len())
        .chain(deferred.streams.values().copied())
        .sum();
    let counts = [
        (
            "history_item_count",
            messages.len(),
            root.history_item_count,
        ),
        (
            "tool_output_count",
            tool_outputs.len() + unreadable_tool_ids.len() + deferred.tool_outputs.len(),
            root.tool_output_count,
        ),
        (
            "subagent_item_count",
            subagent_item_count,
            root.subagent_item_count,
        ),
    ];
    let checked = if everything || deferring {
        &counts[..]
    } else {
        &counts[..1]
    };
    for &(field, actual, expected) in checked {
        if actual != expected {
            return Err(SessionError::CorruptDatabaseValue {
                field,
                reason: format!("expected {expected}, found {actual}"),
            });
        }
    }
    let token_usage = deserialize_json(&root.token_usage, "token usage")?;
    let mut meta: SessionMeta = deserialize_json(&root.metadata, "session metadata")?;
    let permission_generation = connection.query_row(
        "SELECT permission_generation FROM sessions WHERE id = ?1",
        params![id.as_bytes().as_slice()],
        |row| row.get::<_, i64>(0),
    )?;
    meta.permission_generation = from_i64(permission_generation, "sessions.permission_generation")?;
    let space = session_space(connection, id)?;
    let workspace_binding: StoredWorkspaceBinding =
        deserialize_json(&root.workspace_binding, "sessions.workspace_binding")?;
    let write_version = Arc::new(std::sync::atomic::AtomicI64::new(root.write_version));
    let session = Session {
        version: root.format_version,
        id,
        title: root.title,
        cwd: root.cwd,
        model: root.model,
        workspace_binding: Some(Box::new(workspace_binding)),
        space,
        messages: Arc::new(messages),
        token_usage,
        tool_outputs,
        tool_records,
        turn_totals,
        subagent_turn_totals,
        subagent_messages,
        subagent_task_specs,
        subagents,
        usage_by_model,
        usage_by_purpose,
        tool_usage,
        uses,
        meta,
        created_at: root.created_at,
        updated_at: root.updated_at,
        revision: 0,
        content_revision: 0,
        messages_revision: 0,
        epoch: next_epoch(),
        rewrites: 0,
        rewritten: RewriteStamps::default(),
        base_write_version: AtomicI64::new(root.write_version),
        write_version,
        forked_outputs: None,
        unreadable_tool_outputs: unreadable_tool_ids.clone(),
        forked_tasks: None,
        deferred: Arc::new(deferred),
    };
    Ok(Hydrated {
        session,
        write_version: root.write_version,
        logical_bytes: root.logical_bytes,
        scalar_bytes,
        stored_task_specs,
        unreadable_tool_ids,
    })
}

fn root_on(connection: &Connection, id: SessionId) -> Result<RootRow, SessionError> {
    connection
        .query_row(
            "SELECT format_version, title, cwd, model, created_at, updated_at, \
                        write_version, logical_bytes, history_item_count, tool_output_count,\
                        subagent_item_count, token_usage, metadata, workspace_binding \
                 FROM sessions WHERE id = ?1",
            params![id.as_bytes().as_slice()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, i64>(9)?,
                    row.get::<_, i64>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound(id.to_string()).into())
        .and_then(
            |(
                format_version,
                title,
                cwd,
                model,
                created_at,
                updated_at,
                write_version,
                logical_bytes,
                history_item_count,
                tool_output_count,
                subagent_item_count,
                token_usage,
                metadata,
                workspace_binding,
            )| {
                Ok(RootRow {
                    format_version: u32::try_from(format_version).map_err(|_| {
                        SessionError::CorruptDatabaseValue {
                            field: "sessions.format_version",
                            reason: format_version.to_string(),
                        }
                    })?,
                    title,
                    cwd,
                    model,
                    created_at: from_i64(created_at, "sessions.created_at")?,
                    updated_at: from_i64(updated_at, "sessions.updated_at")?,
                    write_version,
                    logical_bytes: from_i64_usize(logical_bytes, "sessions.logical_bytes")?,
                    history_item_count: from_i64_usize(
                        history_item_count,
                        "sessions.history_item_count",
                    )?,
                    tool_output_count: from_i64_usize(
                        tool_output_count,
                        "sessions.tool_output_count",
                    )?,
                    subagent_item_count: from_i64_usize(
                        subagent_item_count,
                        "sessions.subagent_item_count",
                    )?,
                    token_usage,
                    metadata,
                    workspace_binding,
                })
            },
        )
}

impl SessionCursor {
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn write_version(&self) -> i64 {
        self.write_version
    }

    /// What the next load of this session will weigh itself against, so a
    /// writer can see the ceiling coming instead of discovering it on resume.
    pub fn logical_bytes(&self) -> usize {
        self.logical_bytes
    }

    /// Queue ordering can advance a snapshot across an in-flight commit only
    /// when both came from the same live session lineage. Equal IDs and
    /// versions alone cannot distinguish an independently loaded stale copy.
    pub fn shares_lineage<M, U, T>(&self, session: &Session<M, U, T>) -> bool {
        Arc::ptr_eq(&self.lineage, &session.write_version)
    }

    fn new<M, U, T>(
        session: &Session<M, U, T>,
        write_version: i64,
        logical_bytes: usize,
        root_bytes: usize,
        task_spec_bytes: usize,
        digests: RowDigests,
    ) -> Self {
        Self {
            session_id: session.id,
            write_version,
            lineage: Arc::clone(&session.write_version),
            saved_epoch: session.epoch,
            saved_rewrites: session.rewrites,
            saved_history_count: session.messages.len(),
            saved_outputs: SavedOutputs {
                read: session.tool_outputs.keys().cloned().collect(),
                unread: Arc::clone(&session.deferred),
            },
            saved_subagent_counts: session
                .subagent_messages
                .iter()
                .map(|(id, messages)| (id.clone(), messages.len()))
                .chain(
                    session
                        .deferred
                        .streams
                        .iter()
                        .map(|(id, count)| (id.clone(), *count)),
                )
                .collect(),
            logical_bytes,
            root_bytes,
            task_spec_bytes,
            digests,
        }
    }
}

impl RewriteTargets {
    /// `None` when the stamps cannot be read against `cursor`: its clock is
    /// another lineage's, or ahead of this session's. A full save follows.
    fn since<M, U, T>(session: &Session<M, U, T>, cursor: &SessionCursor) -> Option<Self> {
        let tick = cursor.saved_rewrites;
        if session.rewrites != tick && (session.rewrites < tick || !cursor.shares_lineage(session))
        {
            return None;
        }
        let stamped =
            |stamps: &HashMap<String, u64>, id: &str| stamps.get(id).is_some_and(|at| *at > tick);
        let rewritten = &session.rewritten;
        Some(Self {
            history: session.epoch != cursor.saved_epoch
                || rewritten.history > tick
                || cursor.saved_history_count > session.messages.len(),
            tool_outputs: replaced_outputs(session, &cursor.saved_outputs, tick),
            streams: cursor
                .saved_subagent_counts
                .iter()
                .filter(|(id, count)| {
                    session
                        .stored_stream_len(id)
                        .is_none_or(|stored| **count > stored)
                        || stamped(&rewritten.streams, id)
                })
                .map(|(id, _)| id.clone())
                .collect(),
        })
    }

    fn is_empty(&self) -> bool {
        !self.history && self.tool_outputs.is_empty() && self.streams.is_empty()
    }
}

/// The stored outputs of `saved` that `session` no longer holds or replaced since. While its
/// unread set is the saved one, only the stamped ones among those can have been.
fn replaced_outputs<M, U, T>(
    session: &Session<M, U, T>,
    saved: &SavedOutputs,
    tick: u64,
) -> HashSet<String> {
    let stamps = &session.rewritten.tool_outputs;
    let replaced =
        |id: &&String| !session.has_tool_output(id) || stamps.get(*id).is_some_and(|at| *at > tick);
    let read = saved.read.iter().filter(replaced);
    if saved.unread_unchanged(session) {
        let unread = stamps
            .iter()
            .filter(|(id, at)| **at > tick && saved.unread.tool_outputs.contains(*id))
            .map(|(id, _)| id);
        read.chain(unread).cloned().collect()
    } else {
        read.chain(saved.unread.tool_outputs.iter().filter(replaced))
            .cloned()
            .collect()
    }
}

impl RowDigests {
    /// `task_specs` is the text the stream rows hold, keyed by stream.
    fn new<M, U, T>(session: &Session<M, U, T>, task_specs: &HashMap<String, String>) -> Self {
        Self {
            task_specs: session
                .subagent_stream_ids()
                .map(|id| {
                    let digest = task_specs
                        .get(id)
                        .map(|spec| Sha256::digest(spec.as_bytes()).into());
                    (id.clone(), digest)
                })
                .collect(),
            auxiliary: auxiliary_digest(session),
            turn_totals: kept_turns(session)
                .map(|(prompt, invocation, totals)| {
                    (*prompt, (invocation.map(str::to_owned), totals.clone()))
                })
                .collect(),
        }
    }

    fn changed_turns<'a>(
        &'a self,
        saved: &'a RowDigests,
    ) -> impl Iterator<Item = (&'a MessageId, Option<&'a str>, &'a TurnTotals)> {
        self.turn_totals
            .iter()
            .filter(|(prompt, turn)| saved.turn_totals.get(*prompt) != Some(*turn))
            .map(|(prompt, (invocation, totals))| (prompt, invocation.as_deref(), totals))
    }

    fn dropped_turns<'a>(&'a self, saved: &'a RowDigests) -> impl Iterator<Item = &'a MessageId> {
        saved
            .turn_totals
            .keys()
            .filter(|prompt| !self.turn_totals.contains_key(*prompt))
    }

    fn changed_streams<'a>(&'a self, saved: &RowDigests) -> impl Iterator<Item = &'a String> {
        self.task_specs
            .iter()
            .filter(|(id, digest)| saved.task_specs.get(*id) != Some(digest))
            .map(|(id, _)| id)
    }

    fn auxiliary_changed(&self, saved: &RowDigests) -> bool {
        self.auxiliary.is_none() || self.auxiliary != saved.auxiliary
    }
}

/// Map order is unspecified, so usage is sorted before it is encoded.
fn auxiliary_digest<M, U, T>(session: &Session<M, U, T>) -> Option<RowDigest> {
    fn sorted(usage: &HashMap<String, StoredTokenUsage>) -> BTreeMap<&String, &StoredTokenUsage> {
        usage.iter().collect()
    }
    let encoded = serde_json::to_vec(&(
        &session.subagents,
        sorted(&session.usage_by_model),
        sorted(&session.usage_by_purpose),
        &session.tool_usage,
        &session.uses,
    ))
    .ok()?;
    Some(Sha256::digest(encoded).into())
}

impl SerializedRoot {
    fn replace_permissions(
        &mut self,
        connection: &Connection,
        permissions: Option<&str>,
    ) -> Result<(), SessionError> {
        self.metadata = match permissions {
            Some(permissions) => connection.query_row(
                "SELECT json_set(?1, '$.structured_permission_rules', json(?2))",
                params![self.metadata, permissions],
                |row| row.get(0),
            )?,
            None => connection.query_row(
                "SELECT json_remove(?1, '$.structured_permission_rules')",
                params![self.metadata],
                |row| row.get(0),
            )?,
        };
        validate_len("session metadata", self.metadata.len(), MAX_METADATA_BYTES)?;
        Ok(())
    }

    fn fence_permissions(
        &mut self,
        connection: &Connection,
        id: SessionId,
    ) -> Result<(), SessionError> {
        let stored: Option<Option<String>> = connection
            .query_row(
                "SELECT metadata -> '$.structured_permission_rules' FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        match stored {
            Some(stored) => self.replace_permissions(connection, stored.as_deref()),
            None => {
                let metadata: SessionMeta = deserialize_json(&self.metadata, "session metadata")?;
                let mut ids = HashSet::new();
                for record in &metadata.structured_permission_rules {
                    validate_conversation_record(record).map_err(|error| {
                        SessionError::CorruptDatabaseValue {
                            field: "permission rules",
                            reason: error.to_string(),
                        }
                    })?;
                    if !ids.insert(&record.id) {
                        return Err(SessionError::CorruptDatabaseValue {
                            field: "permission rules",
                            reason: "duplicate record ID".into(),
                        });
                    }
                }
                Ok(())
            }
        }
    }

    fn new<M, U, T>(session: &Session<M, U, T>) -> Result<Self, SessionError>
    where
        U: Serialize,
    {
        let binding = session
            .workspace_binding
            .as_deref()
            .cloned()
            .unwrap_or_else(|| StoredWorkspaceBinding::local_from_cwd(&session.cwd));
        Ok(Self {
            token_usage: serialize_json(&session.token_usage, "token usage", MAX_PAYLOAD_BYTES)?,
            metadata: serialize_json(&session.meta, "session metadata", MAX_METADATA_BYTES)?,
            workspace_binding: serialize_json(&binding, "workspace binding", MAX_METADATA_BYTES)?,
        })
    }

    fn bytes(&self) -> usize {
        self.token_usage.len() + self.metadata.len() + self.workspace_binding.len()
    }
}

impl SerializedSession {
    fn new<M, U, T>(session: &Session<M, U, T>) -> Result<Self, SessionError>
    where
        M: Serialize,
        U: Serialize,
        T: Serialize,
    {
        let root = SerializedRoot::new(session)?;
        let messages = prepare_history(&session.messages)?;
        let tool_outputs = prepare_tool_outputs(session.tool_outputs.iter())?;
        let subagent_messages = session
            .subagent_messages
            .iter()
            .map(|(id, values)| Ok((id.clone(), prepare_stream(values)?)))
            .collect::<Result<Vec<_>, SessionError>>()?;
        let task_specs = serialize_task_specs(&session.subagent_task_specs)?;
        let logical_bytes = root.bytes()
            + prepared_bytes(&messages, &tool_outputs, &subagent_messages)
            + task_specs.values().map(String::len).sum::<usize>();
        Ok(Self {
            root,
            messages,
            tool_outputs,
            subagent_messages,
            task_specs,
            logical_bytes,
        })
    }

    fn root_bytes(&self) -> usize {
        self.root.bytes()
    }

    fn task_spec_bytes(&self) -> usize {
        self.task_specs.values().map(String::len).sum()
    }

    fn row_count(&self) -> usize {
        prepared_rows(&self.messages, &self.tool_outputs, &self.subagent_messages)
    }
}

impl PreparedPayload {
    fn new(payload: &str) -> Result<Self, SessionError> {
        Ok(Self {
            stored: compress_payload(payload)?,
            bytes: payload.len(),
        })
    }
}

impl PreparedHistory {
    fn new(payload: &str) -> Result<Self, SessionError> {
        let message: Value = serde_json::from_str(payload).map_err(StorageError::from)?;
        Ok(Self {
            payload: PreparedPayload::new(payload)?,
            hook_delivery: hook_delivery_of(&message),
            task_event: message.get("task_event").is_some().then_some(message),
        })
    }
}

fn prepare_history<M: Serialize>(messages: &[M]) -> Result<Vec<PreparedHistory>, SessionError> {
    messages
        .iter()
        .map(|message| {
            PreparedHistory::new(&serialize_json(message, HISTORY_KIND, MAX_PAYLOAD_BYTES)?)
        })
        .collect()
}

/// A stream's items prepared to insert, with what they say of their calls,
/// `None` where one is no history item.
struct PreparedStream {
    payloads: Vec<PreparedPayload>,
    facts: Option<StreamFacts>,
}

fn prepare_stream<T: Serialize>(values: &[T]) -> Result<PreparedStream, SessionError> {
    let mut facts = Some(StreamFacts::default());
    let mut payloads = Vec::with_capacity(values.len());
    for value in values {
        let payload = serialize_json(value, SUBAGENT_HISTORY_KIND, MAX_PAYLOAD_BYTES)?;
        add_facts(&mut facts, &payload);
        payloads.push(PreparedPayload::new(&payload)?);
    }
    Ok(PreparedStream { payloads, facts })
}

fn prepare_tool_outputs<'a, T: Serialize + 'a>(
    outputs: impl Iterator<Item = (&'a String, &'a Arc<T>)>,
) -> Result<Vec<(String, PreparedPayload)>, SessionError> {
    outputs
        .map(|(id, output)| {
            let payload = serialize_json(output.as_ref(), TOOL_OUTPUT_KIND, MAX_PAYLOAD_BYTES)?;
            Ok((id.clone(), PreparedPayload::new(&payload)?))
        })
        .collect()
}

fn prepared_bytes(
    messages: &[PreparedHistory],
    tool_outputs: &[(String, PreparedPayload)],
    subagent_messages: &[(String, PreparedStream)],
) -> usize {
    messages
        .iter()
        .map(|message| message.payload.bytes)
        .sum::<usize>()
        + tool_outputs
            .iter()
            .map(|(_, payload)| payload.bytes)
            .sum::<usize>()
        + subagent_messages
            .iter()
            .flat_map(|(_, stream)| &stream.payloads)
            .map(|payload| payload.bytes)
            .sum::<usize>()
}

fn prepared_rows(
    messages: &[PreparedHistory],
    tool_outputs: &[(String, PreparedPayload)],
    subagent_messages: &[(String, PreparedStream)],
) -> usize {
    messages.len()
        + tool_outputs.len()
        + subagent_messages
            .iter()
            .map(|(_, stream)| stream.payloads.len())
            .sum::<usize>()
}

fn create_owner_only(path: &Path) -> Result<(), SessionError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => return validate_owner_only_metadata(path, &metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(StorageError::from(error).into()),
    }
    #[cfg(unix)]
    {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(OWNER_FILE_MODE)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path)
        {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(StorageError::from(error).into()),
        }
    }
    #[cfg(not(unix))]
    {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(StorageError::from)?;
    }
    Ok(())
}

fn validate_owner_only_metadata(path: &Path, metadata: &Metadata) -> Result<(), SessionError> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StorageError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "session database path {} is not a regular file",
                path.display()
            ),
        ))
        .into());
    }
    #[cfg(unix)]
    if metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.permissions().mode() & OTHER_USER_PERMISSIONS != 0
    {
        return Err(StorageError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("session database {} must be owned by the current user and inaccessible to other users", path.display()),
        )).into());
    }
    Ok(())
}

/// Checks an existing file without opening it. Closing a descriptor releases
/// every POSIX lock this process holds on that file, SQLite's included, after
/// which another process may reset the WAL index that live connections map.
fn validate_owner_only_existing(path: &Path) -> Result<(), SessionError> {
    validate_owner_only_metadata(
        path,
        &fs::symlink_metadata(path).map_err(StorageError::from)?,
    )
}

fn open_owner_only_existing(path: &Path) -> Result<File, SessionError> {
    validate_owner_only_existing(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32);
    let file = options.open(path).map_err(StorageError::from)?;
    validate_owner_only_metadata(path, &file.metadata().map_err(StorageError::from)?)?;
    Ok(file)
}

/// Checks the sidecars that exist without opening them, for the reason
/// `validate_owner_only_existing` gives.
fn validate_existing_database_sidecars(path: &Path) -> Result<(), SessionError> {
    for suffix in DATABASE_SIDECAR_SUFFIXES {
        let path = database_sidecar(path, suffix);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => validate_owner_only_metadata(&path, &metadata)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StorageError::from(error).into()),
        }
    }
    Ok(())
}

fn requires_cutover(connection: &Connection, version: i64) -> Result<bool, SessionError> {
    Ok((version > 0 && version < SCHEMA_VERSION)
        || (version == SCHEMA_VERSION && prefixed_ids::pending(connection)?))
}

fn open_writable_connection(
    state_dir: &StateDir,
    migration_lock: &File,
    retry: ConnectionRetry<'_>,
    create: bool,
) -> Result<Connection, SessionError> {
    if create {
        fs::create_dir_all(state_dir.path()).map_err(StorageError::from)?;
    }
    ensure_real_directory(state_dir.path(), false).map_err(StorageError::from)?;
    let path = state_dir.path().join(SESSIONS_DB_FILE);
    if create {
        fresh_database::create_database(&path)?;
    } else {
        validate_owner_only_existing(&path)?;
    }
    validate_existing_database_sidecars(&path)?;
    let open = || {
        Ok(Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?)
    };
    let mut connection = retry.run(open)?;
    connection.busy_timeout(if matches!(retry, ConnectionRetry::Ordinary) {
        BUSY_TIMEOUT
    } else {
        Duration::ZERO
    })?;
    let read_version =
        || Ok(connection.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?);
    let version = retry.run(read_version)?;
    if !create && version == 0 {
        return Err(SessionError::UnsupportedSchemaVersion {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    let cutover = requires_cutover(&connection, version)?;
    if cutover {
        try_upgrade_lock(migration_lock).map_err(|_| SessionError::MigrationBlocked {
            found: version,
            supported: SCHEMA_VERSION,
            holders: describe_migration_holders(state_dir, &path),
        })?;
    }
    connection.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_SQLITE_VALUE_BYTES)?;
    if let ConnectionRetry::Runtime(retry) = &retry {
        retry.run(RUNTIME_CONNECTION_SETUP, || {
            configure_wal_retention(&connection, true)
        })?;
        if version == SCHEMA_VERSION {
            retry.run(RUNTIME_CONNECTION_SETUP, || {
                configure_current_schema(&connection)
            })?;
        } else {
            retry.check(RUNTIME_CONNECTION_SETUP)?;
            initialize(&mut connection, state_dir, Some(retry))?;
        }
    } else if let ConnectionRetry::Session(session_retry) = &retry {
        retry.run(|| configure_wal_retention(&connection, true))?;
        if version == SCHEMA_VERSION {
            retry.run(|| configure_current_schema(&connection))?;
        } else {
            session_retry.check(SESSION_OPEN_CONNECTION)?;
            connection.busy_timeout(BUSY_TIMEOUT)?;
            initialize(&mut connection, state_dir, None)?;
            connection.busy_timeout(Duration::ZERO)?;
        }
    } else {
        configure_wal_retention(&connection, true)?;
        initialize(&mut connection, state_dir, None)?;
    }
    if cutover {
        prefixed_ids::finish_files(&connection, state_dir)?;
        downgrade_lock(migration_lock).map_err(StorageError::from)?;
    }
    retry.run(|| configure(&connection))?;
    checkpointer::watch(&mut connection, state_dir)?;
    if let ConnectionRetry::Runtime(retry) = retry {
        retry.check(RUNTIME_CONNECTION_SETUP)?;
    }
    Ok(connection)
}

fn configure_wal_retention(connection: &Connection, persistent: bool) -> Result<(), SessionError> {
    let mut enabled = c_int::from(persistent);
    let result = unsafe {
        ffi::sqlite3_file_control(
            connection.handle(),
            MAIN_DB.as_ptr(),
            ffi::SQLITE_FCNTL_PERSIST_WAL,
            (&raw mut enabled).cast(),
        )
    };
    if result != ffi::SQLITE_OK {
        return Err(SqliteError::SqliteFailure(
            SqliteErrorCode::new(result),
            Some(WAL_PERSISTENCE_CONFIGURATION_FAILED.into()),
        )
        .into());
    }
    connection.pragma_update(None, "journal_size_limit", WAL_RETENTION_LIMIT_BYTES as i64)?;
    Ok(())
}

fn verify_current_schema(connection: &Connection) -> Result<(), SessionError> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        return Err(SessionError::UnsupportedSchemaVersion {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    verify_application_id(connection)
}

fn verify_application_id(connection: &Connection) -> Result<(), SessionError> {
    let application_id: i64 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        return Err(SessionError::CorruptDatabaseValue {
            field: "PRAGMA application_id",
            reason: format!(
                "expected Caudra schema identity {APPLICATION_ID}, found {application_id}; reset required"
            ),
        });
    }
    Ok(())
}

fn verify_empty_database(connection: &Connection) -> Result<(), SessionError> {
    let application_id: i64 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application_id != 0 {
        return Err(SessionError::CorruptDatabaseValue {
            field: "PRAGMA application_id",
            reason: format!(
                "expected 0 for an empty database, found {application_id}; reset required"
            ),
        });
    }
    let object_count: i64 = connection.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?;
    if object_count != 0 {
        return Err(SessionError::CorruptDatabaseValue {
            field: "sqlite_schema",
            reason: "version 0 database is not empty; reset required".into(),
        });
    }
    Ok(())
}

fn quick_check_on(connection: &Connection) -> Result<(), SessionError> {
    let result: String = connection.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if result != "ok" {
        return Err(SessionError::CorruptDatabaseValue {
            field: "PRAGMA quick_check",
            reason: result,
        });
    }
    let foreign_key_errors: i64 =
        connection.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    if foreign_key_errors != 0 {
        return Err(SessionError::CorruptDatabaseValue {
            field: "PRAGMA foreign_key_check",
            reason: format!("{foreign_key_errors} violations"),
        });
    }
    Ok(())
}

fn archive_root(state_dir: &StateDir, create: bool) -> Result<Option<PathBuf>, SessionError> {
    let mut path = state_dir.path().to_path_buf();
    if !ensure_real_directory(&path, false).map_err(StorageError::from)? {
        return Ok(None);
    }
    for component in [super::SESSIONS_DIR, super::ARCHIVE_DIR] {
        path.push(component);
        if !ensure_real_directory(&path, create).map_err(StorageError::from)? {
            return Ok(None);
        }
    }
    Ok(Some(path))
}

fn archive_directory(
    state_dir: &StateDir,
    id: SessionId,
    create: bool,
) -> Result<Option<PathBuf>, SessionError> {
    let Some(mut path) = archive_root(state_dir, create)? else {
        return Ok(None);
    };
    path.push(id.to_string());
    if !ensure_real_directory(&path, create).map_err(StorageError::from)? {
        return Ok(None);
    }
    Ok(Some(path))
}

pub(crate) fn insert_usage(
    connection: &Connection,
    entry: &LedgerEntry,
) -> Result<(), SessionError> {
    let (cost, priced, unpriced) = match entry.cost {
        Some(cost) => (cost, 1, 0),
        None => (0.0, 0, 1),
    };
    let place = usage_place::place(entry.cwd);
    connection.execute(
        "INSERT INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, purpose, \
             ephemeral, subscription, input_tokens, output_tokens, cache_creation, \
             cache_read, cost, priced_turns, unpriced_turns, project, worktree) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) \
         ON CONFLICT(bucket_start, provider, provider_account, model, cwd, purpose, ephemeral, \
             subscription) \
         DO UPDATE SET \
             input_tokens = input_tokens + excluded.input_tokens, \
             output_tokens = output_tokens + excluded.output_tokens, \
             cache_creation = cache_creation + excluded.cache_creation, \
             cache_read = cache_read + excluded.cache_read, \
             cost = cost + excluded.cost, \
             priced_turns = priced_turns + excluded.priced_turns, \
             unpriced_turns = unpriced_turns + excluded.unpriced_turns",
        params![
            entry.bucket_start,
            entry.provider,
            entry.provider_account,
            entry.model,
            entry.cwd,
            entry.purpose.storage_name(),
            i64::from(entry.ephemeral),
            i64::from(entry.subscription),
            to_i64(entry.usage.input, "usage_ledger.input_tokens")?,
            to_i64(entry.usage.output, "usage_ledger.output_tokens")?,
            to_i64(entry.usage.cache_creation, "usage_ledger.cache_creation")?,
            to_i64(entry.usage.cache_read, "usage_ledger.cache_read")?,
            cost,
            priced,
            unpriced,
            place.project,
            place.worktree,
        ],
    )?;
    Ok(())
}

fn record_journal(
    transaction: &Transaction<'_>,
    session: SessionId,
    journal: &[JournalEntry],
) -> Result<(), SessionError> {
    for entry in journal {
        if mail_journal::record(transaction, entry)? == JournalWrite::DigestMismatch {
            warn!(
                %session,
                identity = %entry.identity,
                sender_route = %entry.sender_route,
                message_id = %entry.message_id,
                "journaled delivery has another envelope; kept the first"
            );
        }
    }
    Ok(())
}

/// Writes `usage` under a savepoint inside a save's transaction. The outer
/// error fails the save. The inner one rolled back only the entries, which
/// stay queued for a write of their own.
fn insert_usage_riding(
    transaction: &Transaction<'_>,
    usage: &[LedgerEntry<'_>],
) -> Result<Result<(), SessionError>, SessionError> {
    if usage.is_empty() {
        return Ok(Ok(()));
    }
    transaction.execute_batch(USAGE_SAVEPOINT)?;
    let written = usage
        .iter()
        .try_for_each(|entry| insert_usage(transaction, entry));
    if written.is_err() {
        transaction.execute_batch(USAGE_SAVEPOINT_ROLLBACK)?;
    }
    transaction.execute_batch(USAGE_SAVEPOINT_RELEASE)?;
    Ok(written)
}

fn ensure_real_directory(path: &Path, create: bool) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
            match fs::create_dir(path) {
                Ok(()) => {
                    crate::sync_parent_dir_io(path)?;
                    fs::symlink_metadata(path)?
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    fs::symlink_metadata(path)?
                }
                Err(error) => return Err(error),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing archive access through {}", path.display()),
        ));
    }
    Ok(true)
}

fn remove_state_directory(
    state_dir: &StateDir,
    components: &[&str],
    name: &str,
) -> Result<(), io::Error> {
    let mut root = state_dir.path().to_path_buf();
    for component in components {
        let metadata = match fs::symlink_metadata(&root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("refusing cleanup through {}", root.display()),
            ));
        }
        root.push(component);
    }
    let metadata = match fs::symlink_metadata(&root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing cleanup through {}", root.display()),
        ));
    }
    let target = root.join(name);
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            crate::sync_parent_dir_io(&target)?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(&target)?;
    } else {
        fs::remove_file(&target)?;
    }
    crate::sync_parent_dir_io(&target)?;
    Ok(())
}

fn configure(connection: &Connection) -> Result<(), SessionError> {
    // FULL preserves the prior sync-before-ack durability intent. The journal
    // size limit trims WAL retention after checkpoints and must never justify
    // deleting live sidecars.
    connection.execute_batch(
        "PRAGMA foreign_keys = ON;\
         PRAGMA synchronous = FULL;\
         PRAGMA trusted_schema = OFF;",
    )?;
    Ok(())
}

/// A database newer than this binary is fatal on purpose: opening a schema we
/// cannot read would corrupt it, and a downgrade is never a silent operation.
fn reject_unmigratable(version: i64) -> Result<(), SessionError> {
    if !(0..=SCHEMA_VERSION).contains(&version) {
        return Err(SessionError::UnsupportedSchemaVersion {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(())
}

/// Names the sessions standing in the way of a migration, so the answer to
/// "close them and start again" is not a search of every open terminal.
///
/// Lease files identify sessions only. A `caudra storage` command, a read-only
/// inspector, or an older binary holds the same lock without ever taking one, so
/// an empty list is reported as exactly that rather than as nothing being open.
fn describe_migration_holders(state_dir: &StateDir, path: &Path) -> String {
    let held = held_sessions(state_dir);
    if held.is_empty() {
        return NO_NAMED_HOLDERS.to_owned();
    }
    let mut names = session_names(path);
    let home = paths::home();
    let rows: Vec<[String; 4]> = held
        .into_iter()
        .map(|session| {
            let pid = session
                .pid
                .map_or_else(|| UNKNOWN_PID.to_owned(), |pid| pid.to_string());
            let (project, title) = match names.remove(&session.id) {
                Some(SessionNames { title, cwd }) => (home_relative(cwd, home.as_deref()), title),
                None => (UNKNOWN_PROJECT.to_owned(), UNKNOWN_SESSION_TITLE.to_owned()),
            };
            [pid, session.id.to_string(), project, title]
        })
        .collect();
    holder_table(&rows)
}

/// [`NAMED_HOLDERS`] over a table of PID, session, project and title, one row
/// per held session. The title comes last and unpadded, so no line ends in
/// spaces.
fn holder_table(rows: &[[String; 4]]) -> String {
    let headers = [PID_HEADER, SESSION_HEADER, PROJECT_HEADER, TITLE_HEADER];
    let widths: [usize; 3] = array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].len())
            .fold(headers[column].len(), usize::max)
    });
    let line = |cells: [&str; 4]| {
        let mut line = String::from("\n");
        line.push_str(TABLE_INDENT);
        for (cell, width) in cells.iter().zip(widths) {
            line.push_str(&format!("{cell:<width$}{COLUMN_GAP}"));
        }
        line.push_str(cells[3]);
        line.trim_end().to_owned()
    };
    let mut table = String::from(NAMED_HOLDERS);
    table.push_str(&line(headers));
    for row in rows {
        table.push_str(&line(row.each_ref().map(String::as_str)));
    }
    table
}

/// `cwd` with the home directory spelled `~`, the way a user names a project
/// they have open in a terminal.
fn home_relative(cwd: String, home: Option<&Path>) -> String {
    let Some(rest) = home.and_then(|home| Path::new(&cwd).strip_prefix(home).ok()) else {
        return cwd;
    };
    if rest.as_os_str().is_empty() {
        HOME_TILDE.to_owned()
    } else {
        format!("{HOME_TILDE}{MAIN_SEPARATOR}{}", rest.display())
    }
}

/// [`describe_migration_holders`] for whatever holds the instance lock on the
/// persistent database of `state_dir`, for a command that refuses to rewrite
/// a shared file while another Caudra runs. A running `caudra serve` holds
/// that lock without a session, so it is named first.
pub fn describe_open_sessions(state_dir: &StateDir) -> String {
    let persistent = state_dir.for_class(StateClass::Persistent);
    let path = persistent.path().join(SESSIONS_DB_FILE);
    let Some(server) = held_server(&persistent) else {
        return describe_migration_holders(&persistent, &path);
    };
    let pid = server
        .pid
        .map_or_else(|| UNKNOWN_PID.to_owned(), |pid| pid.to_string());
    if held_sessions(&persistent).is_empty() {
        format!("{STOP_SERVER} (PID {pid}) {START_AGAIN}")
    } else {
        format!(
            "{STOP_SERVER} (PID {pid}), then {}",
            describe_migration_holders(&persistent, &path)
        )
    }
}

/// The title of every session in the persistent database of `state_dir`,
/// read-only and best effort, for naming the sessions that hold a lock.
pub fn persistent_session_titles(state_dir: &StateDir) -> HashMap<SessionId, String> {
    session_names(&state_dir.persistent_path().join(SESSIONS_DB_FILE))
        .into_iter()
        .map(|(id, names)| (id, names.title))
        .collect()
}

struct SessionNames {
    title: String,
    cwd: String,
}

/// Reads names straight from the old schema. Every version of `sessions` has
/// carried `id`, `title` and `cwd`, so this works without the migration that is
/// being blocked, and a failure to read simply leaves the ids unadorned.
fn session_names(path: &Path) -> HashMap<SessionId, SessionNames> {
    let Ok(connection) = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ) else {
        return HashMap::new();
    };
    let Ok(mut statement) = connection.prepare("SELECT id, title, cwd FROM sessions") else {
        return HashMap::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    }) else {
        return HashMap::new();
    };
    rows.flatten()
        .filter_map(|(id, title, cwd)| {
            let id = id_from_bytes(&id, "session id").ok()?;
            let title = truncate_title(title);
            Some((id, SessionNames { title, cwd }))
        })
        .collect()
}

fn truncate_title(mut title: String) -> String {
    if title.len() <= MAX_HOLDER_TITLE_BYTES {
        return title;
    }
    let cut = (0..=MAX_HOLDER_TITLE_BYTES)
        .rev()
        .find(|index| title.is_char_boundary(*index))
        .unwrap_or_default();
    title.truncate(cut);
    title.push_str(TITLE_ELLIPSIS);
    title
}

/// `run_to_completion` takes a bare function pointer, so what this forwards to
/// has to be reachable without a capture.
fn report_backup_progress(progress: BackupProgress) {
    let total = progress.pagecount.max(0) as u64;
    let remaining = progress.remaining.max(0) as u64;
    MIGRATION.report(MigrationEvent::Backup {
        done: total.saturating_sub(remaining),
        total,
    });
}

/// Copies the database into `backups/` before the first migration step, so a
/// failed upgrade leaves the original readable by the version that wrote it.
fn back_up_before_migration(
    connection: &Connection,
    state_dir: &StateDir,
    from: i64,
) -> Result<PathBuf, SessionError> {
    let path = database_migration_backup(state_dir, from)?;
    let mut destination = Connection::open(&path)?;
    Backup::new(connection, &mut destination)?.run_to_completion(
        BACKUP_PAGES_PER_STEP,
        Duration::ZERO,
        Some(report_backup_progress),
    )?;
    destination.close().map_err(|(_, error)| error)?;
    #[cfg(unix)]
    fs::set_permissions(&path, fs::Permissions::from_mode(OWNER_FILE_MODE))
        .map_err(StorageError::from)?;
    Ok(path)
}

fn checkpoint_on(
    connection: &Connection,
    truncate: bool,
) -> Result<CheckpointResult, SessionError> {
    // PASSIVE is normal maintenance. TRUNCATE is explicit idle maintenance
    // because long readers, not the size setting, determine active WAL size.
    let mode = if truncate { "TRUNCATE" } else { "PASSIVE" };
    let sql = format!("PRAGMA wal_checkpoint({mode})");
    let started = Instant::now();
    let checkpoint = connection.query_row(&sql, [], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    });
    add_sync_time(started.elapsed());
    let (busy, logged, checkpointed) = checkpoint?;
    let frames = if (logged, checkpointed) == (UNKNOWN_WAL_FRAMES, UNKNOWN_WAL_FRAMES) {
        None
    } else {
        Some(WalFrames {
            logged: from_i64(logged, "checkpoint log frames")?,
            checkpointed: from_i64(checkpointed, "checkpoint completed frames")?,
        })
    };
    Ok(CheckpointResult {
        busy: from_i64(busy, "checkpoint busy")? != 0,
        frames,
    })
}

/// Steps `PRAGMA incremental_vacuum`, handing each interval of freed pages to
/// `progress`. Callers differ in what they are reporting, an upgrade or a
/// prune, so the vocabulary belongs to them rather than to the loop.
fn vacuum_pages(
    connection: &Connection,
    pages: u32,
    mut progress: impl FnMut(u64, u64),
) -> Result<u64, SessionError> {
    // The pragma yields one row per freed page, so it must be stepped to
    // completion; a single step frees exactly one page.
    let mut statement = connection.prepare(&format!("PRAGMA incremental_vacuum({pages})"))?;
    let mut rows = statement.query([])?;
    let mut freed: u64 = 0;
    while rows.next()?.is_some() {
        freed += 1;
        if freed.is_multiple_of(RECLAIM_PROGRESS_INTERVAL) {
            progress(freed, u64::from(pages));
        }
    }
    Ok(freed)
}

/// Returns the pages a migration freed to the filesystem.
///
/// Rebuilding a `WITHOUT ROWID` table puts every original page on the freelist,
/// so an upgrade that rewrites rows leaves the file larger than it found it: on
/// a 1.9 GB database the schema 10 rewrite grew it to 2.7 GB holding 785 MB of
/// data. Leaving that to the next retention sweep meant the upgrade could look
/// like it had permanently doubled the database for up to a day.
fn reclaim_migration_freelist(connection: &Connection) -> Result<u64, SessionError> {
    // A migration runs before the WAL is configured, and on a database that is
    // not in WAL mode wal_checkpoint reports -1 frames rather than failing.
    let journal: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if journal.eq_ignore_ascii_case(WAL_JOURNAL_MODE) {
        MIGRATION.report(MigrationEvent::Phase {
            label: CHECKPOINT_PHASE,
        });
        checkpoint_on(connection, true)?;
    }
    let freelist = pragma_u64(connection, "freelist_count")?;
    let pages = u32::try_from(freelist).unwrap_or(u32::MAX);
    vacuum_pages(connection, pages, |done, total| {
        MIGRATION.report(MigrationEvent::Reclaiming { done, total });
    })
}

/// Replays [`MIGRATIONS`] from `version` up to [`SCHEMA_VERSION`]. Each step
/// bumps `user_version` inside its own transaction, so an interrupted upgrade
/// leaves the database at a version some binary can open rather than between
/// two of them.
fn migrate_to_current(
    connection: &mut Connection,
    state_dir: &StateDir,
    version: i64,
) -> Result<(), SessionError> {
    verify_application_id(connection)?;
    MIGRATION.report(MigrationEvent::Started {
        from: version,
        to: SCHEMA_VERSION,
    });
    let backup = back_up_before_migration(connection, state_dir, version)?;
    let mut current = version;
    while current < SCHEMA_VERSION {
        let Some(step) = MIGRATIONS.iter().find(|m| m.from == current) else {
            return Err(SessionError::UnsupportedSchemaVersion {
                found: current,
                supported: SCHEMA_VERSION,
            });
        };
        MIGRATION.report(MigrationEvent::Step {
            from: step.from,
            to: step.to,
        });
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Exclusive)?;
        transaction.execute_batch(step.sql)?;
        if step.to == 7 {
            backfill_workspace_bindings(&transaction)?;
        }
        if step.to == 10 {
            compress_existing_payloads(&transaction)?;
        }
        if step.to == 19 {
            transaction.execute_batch(crate::decision_log::SCHEMA)?;
        }
        if step.to == 30 {
            source_code_rename::rewrite_stored(&transaction)?;
        }
        if step.to == 31 {
            transaction.execute_batch(crate::provider_accounts::health::TABLE_V31)?;
            transaction.execute_batch(crate::provider_account_switches::TABLE_V31)?;
        }
        if step.to == 67 {
            for table in [
                crate::provider_accounts::health::TABLE_V67,
                crate::provider_account_switches::TABLE_V67,
                USAGE_LEDGER_TABLE,
                crate::cache_warming::EPISODES_TABLE,
                CREDENTIAL_TABLES_REFILL,
            ] {
                transaction.execute_batch(table)?;
            }
        }
        if step.to == 36 {
            crate::shell_runs::retire(&transaction)?;
        }
        if step.to == 38 {
            crate::shell_runs::migrate(&transaction)?;
        }
        if step.to == 39 {
            crate::background::move_transcripts(&transaction)?;
        }
        if step.to == 41 {
            crate::tool_outputs::import_legacy_outputs(&transaction, state_dir)?;
        }
        if step.to == media_payloads::MEDIA_SCHEMA {
            media_payloads::store_inline_images(&transaction, state_dir)?;
        }
        if step.to == prefixed_ids::VERSION {
            prefixed_ids::rewrite_stored(&transaction)?;
        }
        if step.to == 58 {
            transaction.execute_batch(crate::automation::COMMISSION_TRIGGER_MIGRATION)?;
            for sql in MESSAGING_SCHEMA {
                transaction.execute_batch(sql)?;
            }
            transaction.execute_batch(crate::mail_ingress::IDEMPOTENCY_TABLE_V58)?;
        }
        if step.to == 62 {
            for sql in MEMORY_MIGRATION {
                transaction.execute_batch(sql)?;
            }
        }
        if step.to == 64 {
            transaction.execute_batch(DROP_MAIL_IDEMPOTENCY)?;
            for sql in MAIL_REQUESTS_SCHEMA {
                transaction.execute_batch(sql)?;
            }
        }
        if step.to == 65 {
            transaction.execute_batch(crate::messages::COMMISSION_ANSWER_SCHEMA)?;
        }
        if step.to == 66 {
            local_sessions::retire_remote_workspaces(&transaction)?;
        }
        if step.to == 69 {
            usage_place::backfill(&transaction)?;
        }
        if step.to == 71 {
            for sql in HOOKS_SCHEMA {
                transaction.execute_batch(sql)?;
            }
        }
        if step.to == node_ids::VERSION {
            node_ids::rename_stored(&transaction)?;
        }
        if step.to == peer_names::VERSION {
            peer_names::prefix_stored(&transaction)?;
        }
        if step.to == 77 {
            if transaction.query_row("SELECT EXISTS (SELECT 1 FROM pragma_table_info('memory_sync_forgotten') WHERE name = 'folder')", [], |row| row.get::<_,bool>(0))? {
                transaction.execute_batch("ALTER TABLE memory_sync_forgotten DROP COLUMN folder")?;
            }
            crate::memory_collections::backfill(&transaction)?;
        }
        transaction.pragma_update(None, "user_version", step.to)?;
        MIGRATION.report(MigrationEvent::Phase {
            label: COMMIT_PHASE,
        });
        transaction.commit()?;
        current = step.to;
    }
    let reclaimed = reclaim_migration_freelist(connection)?;
    tracing::info!(
        from = version,
        to = SCHEMA_VERSION,
        backup = %backup.display(),
        reclaimed_pages = reclaimed,
        "migrated session database schema"
    );
    MIGRATION.report(MigrationEvent::Finished {
        from: version,
        to: SCHEMA_VERSION,
    });
    Ok(())
}

/// Moves every payload from the tables [`PAYLOAD_COMPRESSION_SCHEMA`] renamed
/// into their compressed replacements. Rows stream one at a time: this visits
/// every payload in the database, so collecting them first would make peak
/// memory scale with the transcript history.
fn compress_existing_payloads(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    for rewrite in &COMPRESSED_PAYLOAD_TABLES {
        let PayloadRewrite {
            table,
            legacy,
            keys,
            placeholders,
        } = rewrite;
        let key_count = placeholders.matches('?').count();
        let mut select = transaction.prepare(&format!("SELECT {keys}, payload FROM {legacy}"))?;
        let mut insert = transaction.prepare(&format!(
            "INSERT INTO {table} ({keys}, payload, byte_count) \
             VALUES ({placeholders}, ?{}, ?{})",
            key_count + 1,
            key_count + 2
        ))?;
        let counted: i64 =
            transaction.query_row(&format!("SELECT count(*) FROM {legacy}"), [], |row| {
                row.get(0)
            })?;
        let total = from_i64(counted, "legacy payload rows")?;
        let mut rows = select.query([])?;
        let mut moved: u64 = 0;
        let mut stored: u64 = 0;
        MIGRATION.report(MigrationEvent::Rewrite {
            table,
            done: 0,
            total,
        });
        while let Some(row) = rows.next()? {
            let mut values = Vec::with_capacity(key_count + 2);
            for index in 0..key_count {
                values.push(row.get::<_, SqlValue>(index)?);
            }
            let payload: String = row.get(key_count)?;
            let compressed = compress_payload(&payload)?;
            stored += compressed.len() as u64;
            values.push(SqlValue::Blob(compressed));
            values.push(SqlValue::Integer(to_i64(payload.len(), "payload bytes")?));
            insert.execute(params_from_iter(values))?;
            moved += 1;
            // Reporting every row would cost more than the rewrite on a large
            // transcript, and no reader can see that resolution anyway.
            if moved.is_multiple_of(PAYLOAD_PROGRESS_INTERVAL) {
                MIGRATION.report(MigrationEvent::Rewrite {
                    table,
                    done: moved,
                    total,
                });
            }
        }
        MIGRATION.report(MigrationEvent::Rewrite {
            table,
            done: moved,
            total,
        });
        tracing::info!(
            table,
            rows = moved,
            stored_bytes = stored,
            "compressed payloads"
        );
    }
    for rewrite in &COMPRESSED_PAYLOAD_TABLES {
        transaction.execute_batch(&format!("DROP TABLE {};", rewrite.legacy))?;
    }
    Ok(())
}

fn backfill_workspace_bindings(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    let rows = {
        let mut statement = transaction.prepare("SELECT id, cwd FROM sessions")?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
    };
    for (id, cwd) in rows {
        let binding = StoredWorkspaceBinding::local_from_cwd(&cwd);
        let serialized = serialize_json(&binding, "workspace binding", MAX_METADATA_BYTES)?;
        transaction.execute(
            "UPDATE sessions SET workspace_binding = ?1, workspace_source = ?2, \
             workspace_authority = ?3, workspace_principal = ?4, workspace_project = ?5, \
             workspace_cursor = ?6, workspace_cursor_label = ?7, \
             logical_bytes = logical_bytes + length(CAST(?1 AS BLOB)) WHERE id = ?8",
            params![
                serialized,
                binding.trust_anchor(),
                binding.authority_storage_key(),
                binding.principal_id(),
                binding.project_key().as_str(),
                binding.cwd_handle(),
                None::<&str>,
                id,
            ],
        )?;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Runs once a creator lets go of the database it created, where a
    /// reader that opens it then lands.
    static CREATOR_LET_GO: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

fn initialize(
    connection: &mut Connection,
    state_dir: &StateDir,
    retry: Option<&RuntimeRetry<'_>>,
) -> Result<(), SessionError> {
    let setup = retry.map_or(ConnectionRetry::Ordinary, ConnectionRetry::Runtime);
    let version: i64 =
        setup.run(|| Ok(connection.pragma_query_value(None, "user_version", |row| row.get(0))?))?;
    if version == SCHEMA_VERSION {
        return configure_current_schema(connection);
    }
    reject_unmigratable(version)?;

    // Caudra initializers serialize on the existing artifact lock, while the
    // SQLite exclusive mode below also excludes non-cooperating connections.
    // A runtime opener reports the held lock as the busy database it stands
    // for, so it waits out the initializer like any other SQLite writer.
    let _initialization_lock = if retry.is_some() {
        setup.run(|| {
            lock_session_artifacts_within(state_dir, Duration::ZERO)?.ok_or_else(|| {
                SqliteError::SqliteFailure(
                    SqliteErrorCode::new(ffi::SQLITE_BUSY),
                    Some(INITIALIZATION_LOCKED.to_owned()),
                )
                .into()
            })
        })?
    } else {
        lock_session_artifacts(state_dir)?
    };
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == SCHEMA_VERSION {
        return configure_current_schema(connection);
    }
    reject_unmigratable(version)?;
    if version != 0 {
        if retry.is_some() {
            return Err(SessionError::RuntimeMigrationRequired {
                found: version,
                supported: SCHEMA_VERSION,
            });
        }
        migrate_to_current(connection, state_dir, version)?;
        return configure_current_schema(connection);
    }

    // Retain SQLite's exclusive file lock across the empty-header pragmas and
    // schema transaction. This prevents a foreign version-zero database from
    // appearing between validation and the first persistent setting.
    connection.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
    let locked_version = {
        let begin = || {
            Ok(Transaction::new_unchecked(
                connection,
                TransactionBehavior::Exclusive,
            )?)
        };
        let transaction = if let Some(retry) = retry {
            retry.run(RUNTIME_CONNECTION_SETUP, begin)?
        } else {
            begin()?
        };
        let locked_version: i64 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if locked_version != 0 && locked_version != SCHEMA_VERSION {
            return Err(SessionError::UnsupportedSchemaVersion {
                found: locked_version,
                supported: SCHEMA_VERSION,
            });
        }
        if locked_version == 0 {
            verify_empty_database(&transaction)?;
        }
        transaction.commit()?;
        locked_version
    };
    if locked_version == 0 {
        create_schema(connection)?;
    }
    connection.pragma_update(None, "locking_mode", "NORMAL")?;
    // The first access in normal mode lets the exclusive lock go. Entering WAL
    // with it leaves nothing for which the creator must lock the file again,
    // so a reader that opens the moment it is released cannot fail creation.
    connection.pragma_update(None, "journal_mode", "WAL")?;
    #[cfg(test)]
    CREATOR_LET_GO.with_borrow_mut(|hook| hook.as_mut().map(|hook| hook()));
    configure_current_schema(connection)
}

fn create_schema(connection: &mut Connection) -> Result<(), SessionError> {
    connection.pragma_update(None, "page_size", PAGE_SIZE)?;
    connection.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    // A read may already have initialized the empty header, so persist the
    // auto-vacuum pointer map before creating any tables.
    connection.execute_batch("VACUUM")?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Exclusive)?;
    verify_empty_database(&transaction)?;
    transaction.execute_batch(&full_schema())?;
    transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    transaction.commit()?;
    Ok(())
}

fn configure_current_schema(connection: &Connection) -> Result<(), SessionError> {
    // A current database needs no initialization lock; this keeps frequent state
    // opens off the write lock.
    verify_current_schema(connection)?;
    let journal_mode: String =
        connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        connection.pragma_update(None, "journal_mode", "WAL")?;
    }
    verify_auto_vacuum(connection)
}

fn verify_auto_vacuum(connection: &Connection) -> Result<(), SessionError> {
    let auto_vacuum: i64 = connection.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    if auto_vacuum != INCREMENTAL_AUTO_VACUUM {
        return Err(SessionError::CorruptDatabaseValue {
            field: "PRAGMA auto_vacuum",
            reason: format!("expected {INCREMENTAL_AUTO_VACUUM}, found {auto_vacuum}"),
        });
    }
    Ok(())
}

fn validate_scalars<M, U, T>(session: &Session<M, U, T>) -> Result<(), SessionError> {
    validate_len(TITLE_FIELD, session.title.len(), MAX_TITLE_BYTES)?;
    validate_len("session cwd", session.cwd.len(), MAX_PATH_BYTES)?;
    validate_identifier("session model", &session.model)?;
    for id in session
        .tool_outputs
        .keys()
        .chain(session.subagent_messages.keys())
        .chain(session.subagent_task_specs.keys())
        .chain(session.usage_by_model.keys())
        .chain(session.usage_by_purpose.keys())
        .chain(session.meta.unsent_subagent_messages.keys())
    {
        validate_identifier("session identifier", id)?;
    }
    for subagent in &session.subagents {
        validate_identifier("subagent tool id", &subagent.tool_use_id)?;
        if let Some(id) = &subagent.parent_tool_use_id {
            validate_identifier("subagent parent id", id)?;
        }
        if let Some(id) = &subagent.root_tool_use_id {
            validate_identifier("subagent root id", id)?;
        }
        validate_identifier("subagent name", &subagent.name)?;
        if let Some(model) = &subagent.model {
            validate_identifier("subagent model", model)?;
        }
        if let Some(thinking) = &subagent.thinking {
            validate_identifier("subagent thinking", thinking)?;
        }
    }
    if let Some(profile) = &session.meta.system_prompt_profile {
        validate_identifier("system prompt profile", profile)?;
    }
    if let Some(path) = &session.meta.plan_path {
        validate_len("plan path", path.len(), MAX_PATH_BYTES)?;
    }
    if let Some(crate::sessions::StoredPlanTarget::LocalPath { path }) = &session.meta.plan_target {
        validate_len("plan path", path.len(), MAX_PATH_BYTES)?;
    }
    validate_len(
        "draft image count",
        session.meta.input_draft_images.len(),
        MAX_IMAGES_PER_ITEM,
    )?;
    let decoded_image_bytes = session
        .meta
        .input_draft_images
        .iter()
        .try_fold(0usize, |total, image| {
            total.checked_add(usize::try_from(image.decoded_bytes()).ok()?)
        })
        .unwrap_or(usize::MAX);
    validate_len(
        "decoded draft images",
        decoded_image_bytes,
        MAX_DECODED_IMAGE_BYTES,
    )?;
    Ok(())
}

fn validate_identifier(kind: &'static str, value: &str) -> Result<(), SessionError> {
    validate_len(kind, value.len(), MAX_IDENTIFIER_BYTES)
}

fn validate_owner_checkpoint_ids(invocation: &str, task: &str) -> Result<(), SessionError> {
    validate_identifier("job owner invocation id", invocation)?;
    validate_identifier("job owner task id", task)?;
    if invocation.is_empty() || task.is_empty() {
        return Err(SessionError::CorruptDatabaseValue {
            field: OWNER_CHECKPOINT_FIELD,
            reason: EMPTY_OWNER_CHECKPOINT_ID.to_owned(),
        });
    }
    Ok(())
}

fn serialize_task_specs(
    values: &HashMap<String, StoredSubagentTaskSpec>,
) -> Result<HashMap<String, String>, SessionError> {
    values
        .iter()
        .map(|(id, value)| {
            serialize_json(value, "subagent task spec", MAX_PAYLOAD_BYTES)
                .map(|payload| (id.clone(), payload))
        })
        .collect()
}

fn serialize_json<T: Serialize + ?Sized>(
    value: &T,
    kind: &'static str,
    maximum: usize,
) -> Result<String, SessionError> {
    let value = serde_json::to_string(value).map_err(StorageError::from)?;
    validate_len(kind, value.len(), maximum)?;
    validate_json_depth(&value)?;
    Ok(value)
}

fn validate_json_depth(value: &str) -> Result<(), SessionError> {
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for byte in value.bytes() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                validate_len("JSON nesting", depth, MAX_JSON_DEPTH)?;
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// Session metadata without `fields`.
fn metadata_without<'a>(
    metadata: &str,
    fields: impl IntoIterator<Item = &'a str>,
) -> Result<String, SessionError> {
    let mut value: Value = deserialize_json(metadata, "session metadata")?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| SessionError::CorruptDatabaseValue {
            field: "session metadata",
            reason: "expected an object".into(),
        })?;
    for field in fields {
        object.remove(field);
    }
    serialize_json(&value, "session metadata", MAX_METADATA_BYTES)
}

pub(crate) fn deserialize_json<T: DeserializeOwned>(
    value: &str,
    field: &'static str,
) -> Result<T, SessionError> {
    serde_json::from_str(value).map_err(|error| SessionError::CorruptDatabaseValue {
        field,
        reason: error.to_string(),
    })
}

/// The single point where a payload becomes stored bytes. Callers keep the
/// uncompressed length for `byte_count`, which `logical_bytes`, the trim
/// threshold and the history-discovery bounds all read.
pub(crate) fn compress_payload(payload: &str) -> Result<Vec<u8>, SessionError> {
    validate_len(PAYLOAD_FIELD, payload.len(), MAX_DECOMPRESSED_PAYLOAD_BYTES)?;
    zstd::bulk::compress(payload.as_bytes(), PAYLOAD_COMPRESSION_LEVEL).map_err(|error| {
        SessionError::CorruptDatabaseValue {
            field: PAYLOAD_FIELD,
            reason: error.to_string(),
        }
    })
}

/// Decodes the frames in `stored` with the window [`compress_payload`] could have written.
pub(crate) fn payload_decoder(stored: &[u8]) -> io::Result<Decoder<'static, &[u8]>> {
    let mut decoder = Decoder::with_buffer(stored)?;
    decoder.window_log_max(MAX_PAYLOAD_WINDOW_LOG)?;
    Ok(decoder)
}

/// A payload that fails to decode is a named error rather than a panic: before
/// compression a damaged row still parsed as text, and afterwards it fails at
/// the frame instead.
pub(crate) fn decompress_payload(
    stored: &[u8],
    field: &'static str,
) -> Result<String, SessionError> {
    let corrupt = |reason: String| SessionError::CorruptDatabaseValue {
        field,
        reason: format!("{PAYLOAD_DECOMPRESSION_FAILED}: {reason}"),
    };
    let mut decoded = Vec::new();
    payload_decoder(stored)
        .and_then(|decoder| {
            decoder
                .take(MAX_DECOMPRESSED_PAYLOAD_BYTES as u64 + 1)
                .read_to_end(&mut decoded)
        })
        .map_err(|error| corrupt(error.to_string()))?;
    if decoded.len() > MAX_DECOMPRESSED_PAYLOAD_BYTES {
        return Err(corrupt(format!(
            "decodes past {MAX_DECOMPRESSED_PAYLOAD_BYTES} bytes"
        )));
    }
    String::from_utf8(decoded).map_err(|error| SessionError::CorruptDatabaseValue {
        field,
        reason: error.to_string(),
    })
}

/// Decompresses and parses stored payloads, spreading the work across cores
/// once there is enough of it to pay for the threads.
///
/// Reading rows stays on the connection's thread, because a SQLite connection
/// is not shareable, but everything after the read is per-row and independent.
/// This is where loading a large session spends its time: one real session
/// holds 317 MB of JSON across 43,889 rows, and decompressing it costs about
/// 0.3 s against seconds of parsing.
fn decode_payloads<T: DeserializeOwned + Send>(
    stored: Vec<Vec<u8>>,
    field: &'static str,
) -> Result<Vec<T>, SessionError> {
    decode_payloads_with(stored, field, decode_payload)
}

fn decode_payloads_with<T: Send>(
    stored: Vec<Vec<u8>>,
    field: &'static str,
    decode_payload: fn(&[u8], &'static str) -> Result<T, SessionError>,
) -> Result<Vec<T>, SessionError> {
    let workers = decode_workers(stored.len());
    if workers == 1 {
        return stored
            .iter()
            .map(|payload| decode_payload(payload, field))
            .collect();
    }
    let chunk = stored.len().div_ceil(workers);
    thread::scope(|scope| {
        let handles: Vec<_> = stored
            .chunks(chunk)
            .map(|rows| {
                scope.spawn(move || {
                    rows.iter()
                        .map(|payload| decode_payload(payload, field))
                        .collect::<Result<Vec<T>, SessionError>>()
                })
            })
            .collect();
        let mut values = Vec::with_capacity(stored.len());
        for handle in handles {
            values.extend(
                handle
                    .join()
                    .map_err(|_| SessionError::CorruptDatabaseValue {
                        field,
                        reason: DECODE_WORKER_PANICKED.to_owned(),
                    })??,
            );
        }
        Ok(values)
    })
}

/// One worker below the threshold, so a small session never pays for a thread
/// it cannot keep busy.
fn decode_workers(rows: usize) -> usize {
    if rows < PARALLEL_DECODE_MIN_ROWS {
        return 1;
    }
    available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(1)
        .min(rows.div_ceil(PARALLEL_DECODE_MIN_ROWS))
}

fn decode_payload<T: DeserializeOwned>(
    stored: &[u8],
    field: &'static str,
) -> Result<T, SessionError> {
    deserialize_json(&decompress_payload(stored, field)?, field)
}

/// A payload whose frame is intact but whose JSON this build cannot read, as
/// the reason. Damaged bytes still fail the load.
fn decode_readable_payload<T: DeserializeOwned>(
    stored: &[u8],
    field: &'static str,
) -> Result<Result<T, String>, SessionError> {
    let text = decompress_payload(stored, field)?;
    Ok(serde_json::from_str(&text).map_err(|error| error.to_string()))
}

/// Reads one stored payload column and returns the JSON text it holds.
fn payload_from_row(
    row: &rusqlite::Row<'_>,
    index: usize,
    field: &'static str,
) -> Result<String, SessionError> {
    let stored: Vec<u8> = row.get(index)?;
    decompress_payload(&stored, field)
}

fn validate_len(kind: &'static str, actual: usize, maximum: usize) -> Result<(), SessionError> {
    if actual > maximum {
        return Err(SessionError::LimitExceeded {
            kind,
            actual,
            maximum,
        });
    }
    Ok(())
}

/// The space to store a session of `space` in: the one that took over, when that
/// was deleted meanwhile. An ephemeral database has no spaces to look that up in.
fn stored_space(
    transaction: &Transaction<'_>,
    state_dir: &StateDir,
    space: Option<SpaceId>,
) -> Result<Option<String>, SessionError> {
    let space = match space {
        Some(space) if !state_dir.is_ephemeral() => spaces::resolve(transaction, space)?,
        space => space,
    };
    Ok(space.map(|space| space.to_string()))
}

fn insert_root<M, U, T>(
    transaction: &Transaction<'_>,
    state_dir: &StateDir,
    session: &Session<M, U, T>,
    space: Option<SpaceId>,
    serialized: &SerializedSession,
) -> Result<(), SessionError> {
    transaction.execute(
        "INSERT INTO sessions (\
             id, format_version, title, cwd, model, created_at, updated_at, write_version,\
             logical_bytes, history_item_count, tool_output_count, subagent_item_count,\
             token_usage, metadata, workspace_binding, space_id\
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            session.id.as_bytes().as_slice(),
            i64::from(session.version),
            session.title,
            session.cwd,
            session.model,
            to_i64(session.created_at, "created_at")?,
            to_i64(session.updated_at, "updated_at")?,
            to_i64(serialized.logical_bytes, "logical_bytes")?,
            to_i64(session.messages.len(), "history item count")?,
            to_i64(session.stored_tool_output_count(), "tool output count")?,
            to_i64(session.stored_subagent_item_count(), "subagent item count")?,
            serialized.root.token_usage,
            serialized.root.metadata,
            serialized.root.workspace_binding,
            stored_space(transaction, state_dir, space)?,
        ],
    )?;
    Ok(())
}

fn update_root<M, U, T>(
    transaction: &Transaction<'_>,
    state_dir: &StateDir,
    session: &Session<M, U, T>,
    serialized: &SerializedSession,
    expected: i64,
) -> Result<(), SessionError> {
    update_root_values(
        transaction,
        state_dir,
        session,
        &serialized.root,
        serialized.logical_bytes,
        expected,
    )
}

fn ensure_write_version(
    connection: &Connection,
    id: SessionId,
    expected: i64,
) -> Result<(), SessionError> {
    let actual = connection
        .query_row(
            "SELECT write_version FROM sessions WHERE id = ?1",
            params![id.as_bytes().as_slice()],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    match actual {
        Some(actual) if actual == expected => Ok(()),
        Some(actual) => Err(SessionError::ConcurrentSessionWriter {
            id,
            expected,
            actual,
        }),
        None => Err(StorageError::NotFound(id.to_string()).into()),
    }
}

fn update_root_values<M, U, T>(
    transaction: &Transaction<'_>,
    state_dir: &StateDir,
    session: &Session<M, U, T>,
    root: &SerializedRoot,
    logical_bytes: usize,
    expected: i64,
) -> Result<(), SessionError> {
    let stored: Option<(String, bool)> = transaction
        .query_row(
            "SELECT workspace_binding, space_id IS NULL FROM sessions WHERE id = ?1",
            params![session.id.as_bytes().as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let mut space = None;
    if let Some((stored, undecided)) = stored {
        let stored: StoredWorkspaceBinding =
            deserialize_json(&stored, "sessions.workspace_binding")?;
        let next: StoredWorkspaceBinding =
            deserialize_json(&root.workspace_binding, "sessions.workspace_binding")?;
        if !stored.same_workspace_identity(&next) {
            return Err(SessionError::WorkspaceIdentityImmutable);
        }
        if undecided {
            space = stored_space(transaction, state_dir, session.space)?;
        }
    }
    let changed = transaction.execute(
        "UPDATE sessions SET \
             format_version = ?1, title = ?2, cwd = ?3, model = ?4,\
             created_at = ?5, updated_at = ?6, write_version = write_version + 1,\
             logical_bytes = ?7, history_item_count = ?8, tool_output_count = ?9,\
             subagent_item_count = ?10, token_usage = ?11, metadata = ?12,\
             workspace_binding = ?13, space_id = coalesce(space_id, ?16) \
         WHERE id = ?14 AND write_version = ?15",
        params![
            i64::from(session.version),
            session.title,
            session.cwd,
            session.model,
            to_i64(session.created_at, "created_at")?,
            to_i64(session.updated_at, "updated_at")?,
            to_i64(logical_bytes, "logical_bytes")?,
            to_i64(session.messages.len(), "history item count")?,
            to_i64(session.stored_tool_output_count(), "tool output count")?,
            to_i64(session.stored_subagent_item_count(), "subagent item count")?,
            root.token_usage,
            root.metadata,
            root.workspace_binding,
            session.id.as_bytes().as_slice(),
            expected,
            space,
        ],
    )?;
    if changed != 1 {
        let actual = transaction
            .query_row(
                "SELECT write_version FROM sessions WHERE id = ?1",
                params![session.id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        return match actual {
            Some(actual) => Err(SessionError::ConcurrentSessionWriter {
                id: session.id,
                expected,
                actual,
            }),
            None => Err(StorageError::NotFound(session.id.to_string()).into()),
        };
    }
    Ok(())
}

fn enqueue_cleanup_jobs(
    transaction: &Transaction<'_>,
    id: SessionId,
    kinds: &[&str],
) -> Result<(), SessionError> {
    for kind in kinds {
        transaction.execute(
            "INSERT INTO cleanup_jobs (session_id, kind, next_attempt_ms) VALUES (?1, ?2, 0) \
             ON CONFLICT(session_id, kind) DO UPDATE SET next_attempt_ms = 0",
            params![id.as_bytes().as_slice(), kind],
        )?;
    }
    Ok(())
}

/// Total size of regular files below `path`, following no symlinks. Missing
/// or unreadable entries count as zero because this feeds diagnostics only.
pub(super) fn directory_bytes(path: &Path) -> u64 {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return 0;
    };
    if metadata.is_file() {
        return metadata.len();
    }
    if !metadata.is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| directory_bytes(&entry.path()))
        .sum()
}

fn register_archive(
    transaction: &Transaction<'_>,
    archive: &PreparedArchive,
) -> Result<(), SessionError> {
    transaction.execute(
        "INSERT INTO pending_archives \
         (session_id, expected_write_version, pending_name, byte_count) \
         VALUES (?1, ?2, ?3, ?4)",
        params![
            archive.session_id.as_bytes().as_slice(),
            archive.expected_write_version,
            &archive.pending_name,
            to_i64(archive.bytes, "pending archive bytes")?
        ],
    )?;
    Ok(())
}

/// Deletes the stored rows `targets` replaces or removes, returning their
/// logical bytes. A stream the session no longer has loses its row too.
fn delete_targets<M, U, T>(
    transaction: &Transaction<'_>,
    session: &Session<M, U, T>,
    targets: &RewriteTargets,
) -> Result<usize, SessionError> {
    let id = session.id.as_bytes();
    let mut removed = 0usize;
    if targets.history {
        removed += deleted_bytes(
            transaction,
            "DELETE FROM main_history_items WHERE session_id = ?1 RETURNING byte_count",
            params![id.as_slice()],
        )?;
    }
    for tool_id in &targets.tool_outputs {
        removed += deleted_bytes(
            transaction,
            "DELETE FROM tool_outputs WHERE session_id = ?1 AND tool_id = ?2 \
             RETURNING byte_count",
            params![id.as_slice(), tool_id],
        )?;
    }
    for stream in &targets.streams {
        removed += deleted_bytes(
            transaction,
            "DELETE FROM subagent_history_items WHERE session_id = ?1 AND subagent_id = ?2 \
             RETURNING byte_count",
            params![id.as_slice(), stream],
        )?;
        if !session.has_subagent_stream(stream) {
            transaction.execute(
                "DELETE FROM subagent_streams WHERE session_id = ?1 AND subagent_id = ?2",
                params![id.as_slice(), stream],
            )?;
        }
    }
    Ok(removed)
}

fn deleted_bytes(
    transaction: &Transaction<'_>,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<usize, SessionError> {
    let mut statement = transaction.prepare_cached(sql)?;
    let mut rows = statement.query(params)?;
    let mut bytes = 0usize;
    while let Some(row) = rows.next()? {
        bytes = bytes.saturating_add(from_i64_usize(row.get(0)?, DELETED_BYTES_FIELD)?);
    }
    Ok(bytes)
}

/// Deletes the rows a full save writes again, keeping the tool outputs and
/// subagent streams `session` holds unread, whose logical bytes it returns.
fn clear_children<M, U, T>(
    transaction: &Transaction<'_>,
    session: &Session<M, U, T>,
) -> Result<usize, SessionError> {
    let id = session.id.as_bytes();
    for table in [
        "main_history_items",
        "subagents",
        MODEL_USAGE.name,
        PURPOSE_USAGE.name,
        "turn_totals",
    ] {
        transaction.execute(
            &format!("DELETE FROM {table} WHERE session_id = ?1"),
            params![id.as_slice()],
        )?;
    }
    if session.is_fully_read() {
        for table in ["tool_outputs", "subagent_streams"] {
            transaction.execute(
                &format!("DELETE FROM {table} WHERE session_id = ?1"),
                params![id.as_slice()],
            )?;
        }
        return Ok(0);
    }
    let stored_outputs = query_keys(
        transaction,
        "SELECT tool_id FROM tool_outputs WHERE session_id = ?1",
        session.id,
    )?;
    for tool_id in stored_outputs
        .iter()
        .filter(|tool_id| !session.is_deferred_output(tool_id))
    {
        transaction.execute(
            "DELETE FROM tool_outputs WHERE session_id = ?1 AND tool_id = ?2",
            params![id.as_slice(), tool_id],
        )?;
    }
    let stored_streams = query_keys(
        transaction,
        "SELECT subagent_id FROM subagent_streams WHERE session_id = ?1",
        session.id,
    )?;
    for stream in stored_streams
        .iter()
        .filter(|stream| !session.is_deferred_stream(stream))
    {
        transaction.execute(
            "DELETE FROM subagent_streams WHERE session_id = ?1 AND subagent_id = ?2",
            params![id.as_slice(), stream],
        )?;
    }
    let mut unread_bytes = 0usize;
    for sql in [
        "SELECT coalesce(sum(byte_count), 0) FROM tool_outputs WHERE session_id = ?1",
        "SELECT coalesce(sum(byte_count), 0) FROM subagent_history_items WHERE session_id = ?1",
    ] {
        let bytes = transaction.query_row(sql, params![id.as_slice()], |row| row.get(0))?;
        unread_bytes = unread_bytes.saturating_add(from_i64_usize(bytes, DELETED_BYTES_FIELD)?);
    }
    Ok(unread_bytes)
}

/// [`ensure_unread_rows_stored`] for a delta save, read from `cursor` rather
/// than storage: the version check its save makes holds storage at what the
/// cursor's commit stored, so a copy that holds a row unread which that commit
/// replaced or removed is refused without a scan under the write lock.
fn ensure_unread_rows_saved<M, U, T>(
    session: &Session<M, U, T>,
    cursor: &SessionCursor,
) -> Result<(), SessionError> {
    if cursor.saved_outputs.unread_unchanged(session) {
        return Ok(());
    }
    let outputs_saved = session
        .deferred
        .tool_outputs
        .iter()
        .all(|id| cursor.saved_outputs.contains(id));
    let streams_saved = session
        .deferred
        .streams
        .iter()
        .all(|(id, count)| cursor.saved_subagent_counts.get(id) == Some(count));
    if outputs_saved && streams_saved {
        Ok(())
    } else {
        Err(SessionError::StaleUnreadRows { id: session.id })
    }
}

/// Refuses to save `session` over rows it holds unread that a newer save of
/// it replaced or removed, which the save would keep and count as they were
/// read: every unread output must be stored, and every unread stream must
/// hold as many items as it did then.
fn ensure_unread_rows_stored<M, U, T>(
    transaction: &Transaction<'_>,
    session: &Session<M, U, T>,
) -> Result<(), SessionError> {
    if session.is_fully_read() {
        return Ok(());
    }
    let id = session.id.as_bytes();
    let stale = || SessionError::StaleUnreadRows { id: session.id };
    let mut statement =
        transaction.prepare_cached("SELECT tool_id FROM tool_outputs WHERE session_id = ?1")?;
    let mut rows = statement.query(params![id.as_slice()])?;
    let mut stored = 0;
    while let Some(row) = rows.next()? {
        let tool_id =
            row.get_ref(0)?
                .as_str()
                .map_err(|error| SessionError::CorruptDatabaseValue {
                    field: "tool_outputs.tool_id",
                    reason: error.to_string(),
                })?;
        stored += usize::from(session.is_deferred_output(tool_id));
    }
    if stored != session.deferred_tool_output_count() {
        return Err(stale());
    }
    let mut statement = transaction.prepare_cached(
        "SELECT count(*) FROM subagent_history_items WHERE session_id = ?1 AND subagent_id = ?2",
    )?;
    for (stream, &expected) in &session.deferred.streams {
        let count: i64 = statement.query_row(params![id.as_slice(), stream], |row| row.get(0))?;
        if from_i64_usize(count, "subagent_history_items.count")? != expected {
            return Err(stale());
        }
    }
    Ok(())
}

/// A session moving out of `cwd` with a pending revert of its own could not
/// settle it after the move. Another session's revert blocks only when it
/// put back files, which leave the checkout in the reverted state a moving
/// session could carry off. A revert of its conversation alone stays in its
/// history and concerns no one else.
fn relocation_revert_blocker_on(
    connection: &Connection,
    cwd: &str,
    is_moving: impl Fn(SessionId) -> bool,
) -> Result<Option<SessionId>, SessionError> {
    let mut statement = connection.prepare(
        "SELECT id, json_extract(metadata, '$.pending_revert.file_status') IS NOT NULL \
         FROM sessions WHERE cwd = ?1 \
         AND json_extract(metadata, '$.pending_revert') IS NOT NULL",
    )?;
    let mut rows = statement.query(params![cwd])?;
    while let Some(row) = rows.next()? {
        let id = id_from_bytes(&row.get::<_, Vec<u8>>(0)?, "sessions.id")?;
        if row.get::<_, bool>(1)? || is_moving(id) {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn is_tombstoned(transaction: &Transaction<'_>, id: SessionId) -> Result<bool, SessionError> {
    Ok(transaction
        .query_row(
            "SELECT 1 FROM session_tombstones WHERE session_id = ?1",
            params![id.as_bytes().as_slice()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn deleted_version(
    transaction: &Transaction<'_>,
    id: SessionId,
) -> Result<Option<i64>, SessionError> {
    Ok(transaction
        .query_row(
            "SELECT deleted_version FROM session_tombstones WHERE session_id = ?1",
            params![id.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

fn insert_children<M, U, T>(
    transaction: &Transaction<'_>,
    session: &Session<M, U, T>,
    serialized: &SerializedSession,
    unread_records: &HashMap<String, String>,
) -> Result<(), SessionError> {
    for (ordinal, payload) in serialized.messages.iter().enumerate() {
        insert_history(transaction, session.id, ordinal, payload)?;
    }
    for (id, payload) in &serialized.tool_outputs {
        insert_tool_output(transaction, session, id, payload, unread_records)?;
    }
    upsert_streams(
        transaction,
        session.id,
        session.subagent_messages.keys(),
        &serialized.task_specs,
    )?;
    for (id, stream) in &serialized.subagent_messages {
        for (ordinal, payload) in stream.payloads.iter().enumerate() {
            insert_subagent_history(transaction, session.id, id, ordinal, payload)?;
        }
        let count = stream.payloads.len();
        write_stream_facts(transaction, session.id, id, 0, stream.facts.as_ref(), count)?;
    }
    upsert_turn_totals(transaction, session.id, kept_turns(session))?;
    replace_auxiliary(transaction, session)
}

/// Every turn `session` keeps totals of, with the subagent run it belongs
/// to, `None` for the main conversation's.
fn kept_turns<M, U, T>(
    session: &Session<M, U, T>,
) -> impl Iterator<Item = (&MessageId, Option<&str>, &TurnTotals)> {
    let main = session
        .turn_totals
        .iter()
        .map(|(prompt, totals)| (prompt, None, totals));
    let subagents = session
        .subagent_turn_totals
        .iter()
        .flat_map(|(invocation, turns)| {
            turns
                .iter()
                .map(move |(prompt, totals)| (prompt, Some(invocation.as_str()), totals))
        });
    main.chain(subagents)
}

fn upsert_turn_totals<'a>(
    transaction: &Transaction<'_>,
    session_id: SessionId,
    turns: impl IntoIterator<Item = (&'a MessageId, Option<&'a str>, &'a TurnTotals)>,
) -> Result<(), SessionError> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO turn_totals (\
             session_id, prompt_id, input_tokens, output_tokens, cache_creation_input_tokens,\
             cache_read_input_tokens, cost_usd, model, provider, duration_ms, invocation_id\
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
         ON CONFLICT(session_id, prompt_id) DO UPDATE SET \
             input_tokens = excluded.input_tokens, output_tokens = excluded.output_tokens,\
             cache_creation_input_tokens = excluded.cache_creation_input_tokens,\
             cache_read_input_tokens = excluded.cache_read_input_tokens,\
             cost_usd = excluded.cost_usd, model = excluded.model,\
             provider = excluded.provider, duration_ms = excluded.duration_ms,\
             invocation_id = excluded.invocation_id",
    )?;
    for (prompt, invocation, totals) in turns {
        statement.execute(params![
            session_id.as_bytes().as_slice(),
            prompt.as_bytes().as_slice(),
            to_i64(totals.input_tokens, "turn_totals.input_tokens")?,
            to_i64(totals.output_tokens, "turn_totals.output_tokens")?,
            to_i64(
                totals.cache_creation_input_tokens,
                "turn_totals.cache_creation_input_tokens"
            )?,
            to_i64(
                totals.cache_read_input_tokens,
                "turn_totals.cache_read_input_tokens"
            )?,
            totals.cost_usd,
            totals.model,
            totals.provider,
            totals
                .duration_ms
                .map(|duration| to_i64(duration, "turn_totals.duration_ms"))
                .transpose()?,
            invocation,
        ])?;
    }
    Ok(())
}

fn delete_turn_totals<'a>(
    transaction: &Transaction<'_>,
    session_id: SessionId,
    prompts: impl IntoIterator<Item = &'a MessageId>,
) -> Result<(), SessionError> {
    let mut statement = transaction
        .prepare_cached("DELETE FROM turn_totals WHERE session_id = ?1 AND prompt_id = ?2")?;
    for prompt in prompts {
        statement.execute(params![
            session_id.as_bytes().as_slice(),
            prompt.as_bytes().as_slice()
        ])?;
    }
    Ok(())
}

/// The main conversation's turns, then each subagent run's, by invocation.
type StoredTurns = (
    HashMap<MessageId, TurnTotals>,
    HashMap<String, HashMap<MessageId, TurnTotals>>,
);

fn query_turn_totals(connection: &Connection, id: SessionId) -> Result<StoredTurns, SessionError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {TURN_TOTALS_COLUMNS}, prompt_id, invocation_id \
         FROM turn_totals WHERE session_id = ?1"
    ))?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let (mut main, mut subagents) = StoredTurns::default();
    while let Some(row) = rows.next()? {
        let totals = turn_totals_of(row)?;
        let prompt = id_from_bytes(&row.get::<_, Vec<u8>>(8)?, "turn_totals.prompt_id")?;
        let turns = match row.get::<_, Option<String>>(9)? {
            Some(invocation) => subagents.entry(invocation).or_default(),
            None => &mut main,
        };
        turns.insert(prompt, totals);
    }
    Ok((main, subagents))
}

/// The totals a row of `turn_totals` holds, read from its first columns as
/// [`TURN_TOTALS_COLUMNS`] lists them.
fn turn_totals_of(row: &Row<'_>) -> Result<TurnTotals, SessionError> {
    Ok(TurnTotals {
        input_tokens: from_i64(row.get(0)?, "turn_totals.input_tokens")?,
        output_tokens: from_i64(row.get(1)?, "turn_totals.output_tokens")?,
        cache_creation_input_tokens: from_i64(
            row.get(2)?,
            "turn_totals.cache_creation_input_tokens",
        )?,
        cache_read_input_tokens: from_i64(row.get(3)?, "turn_totals.cache_read_input_tokens")?,
        cost_usd: row.get(4)?,
        model: row.get(5)?,
        provider: row.get(6)?,
        duration_ms: row
            .get::<_, Option<i64>>(7)?
            .map(|duration| from_i64(duration, "turn_totals.duration_ms"))
            .transpose()?,
    })
}

fn insert_history(
    transaction: &Transaction<'_>,
    session_id: SessionId,
    ordinal: usize,
    history: &PreparedHistory,
) -> Result<(), SessionError> {
    if let Some(message) = &history.task_event {
        accept_owned_job_event(transaction, session_id, &JobOwner::Main, message)?;
    }
    if let Some(delivery) = &history.hook_delivery {
        accept_hook_delivery(transaction, session_id, delivery)?;
    }
    transaction.execute(
        "INSERT INTO main_history_items (session_id, ordinal, payload, byte_count) \
         VALUES (?1, ?2, ?3, ?4)",
        params![
            session_id.as_bytes().as_slice(),
            to_i64(ordinal, "history ordinal")?,
            history.payload.stored,
            to_i64(history.payload.bytes, "history payload bytes")?
        ],
    )?;
    Ok(())
}

/// `unread_records` holds the stored records of outputs replaced while
/// unread, written for those the session holds no record of.
fn insert_tool_output<M, U, T>(
    transaction: &Transaction<'_>,
    session: &Session<M, U, T>,
    id: &str,
    payload: &PreparedPayload,
    unread_records: &HashMap<String, String>,
) -> Result<(), SessionError> {
    let record = match session.tool_records.get(id) {
        Some(record) => (!record.is_empty())
            .then(|| serde_json::to_string(record))
            .transpose()
            .map_err(StorageError::from)?,
        None => unread_records.get(id).cloned(),
    };
    transaction.execute(
        "INSERT INTO tool_outputs (session_id, tool_id, payload, byte_count, record) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            session.id.as_bytes().as_slice(),
            id,
            payload.stored,
            to_i64(payload.bytes, "tool output payload bytes")?,
            record
        ],
    )?;
    Ok(())
}

fn upsert_streams<'a>(
    transaction: &Transaction<'_>,
    session_id: SessionId,
    streams: impl IntoIterator<Item = &'a String>,
    task_specs: &HashMap<String, String>,
) -> Result<(), SessionError> {
    // The parent stream row is durable even when its history is empty, which
    // preserves completed and resumable empty subagents.
    for id in streams {
        transaction.execute(
            "INSERT INTO subagent_streams (session_id, subagent_id, task_spec) \
             VALUES (?1, ?2, ?3) \
             ON CONFLICT(session_id, subagent_id) DO UPDATE SET task_spec = excluded.task_spec",
            params![session_id.as_bytes().as_slice(), id, task_specs.get(id)],
        )?;
    }
    Ok(())
}

fn insert_subagent_history(
    transaction: &Transaction<'_>,
    session_id: SessionId,
    subagent_id: &str,
    ordinal: usize,
    payload: &PreparedPayload,
) -> Result<(), SessionError> {
    transaction.execute(
        "INSERT INTO subagent_history_items \
         (session_id, subagent_id, ordinal, payload, byte_count) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            session_id.as_bytes().as_slice(),
            subagent_id,
            to_i64(ordinal, "subagent history ordinal")?,
            payload.stored,
            to_i64(payload.bytes, "subagent payload bytes")?
        ],
    )?;
    Ok(())
}

fn replace_auxiliary<M, U, T>(
    transaction: &Transaction<'_>,
    session: &Session<M, U, T>,
) -> Result<(), SessionError> {
    transaction.execute(
        "DELETE FROM subagents WHERE session_id = ?1",
        params![session.id.as_bytes().as_slice()],
    )?;
    for (ordinal, subagent) in session.subagents.iter().enumerate() {
        transaction.execute(
            "INSERT INTO subagents (\
                 session_id, ordinal, tool_use_id, parent_tool_use_id, root_tool_use_id, name, model,\
                 outcome, thinking, fast\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                session.id.as_bytes().as_slice(),
                to_i64(ordinal, "subagent ordinal")?,
                subagent.tool_use_id,
                subagent.parent_tool_use_id,
                subagent.root_tool_use_id,
                subagent.name,
                subagent.model,
                subagent.outcome.storage_name(),
                subagent.thinking,
                subagent.fast,
            ],
        )?;
    }
    let usage_by_model = current_model_usage(
        transaction,
        session.id,
        session.created_at,
        &session.usage_by_model,
    )?;
    replace_usage(transaction, &MODEL_USAGE, session.id, &usage_by_model)?;
    replace_usage(
        transaction,
        &PURPOSE_USAGE,
        session.id,
        &session.usage_by_purpose,
    )?;
    transaction.execute(
        "DELETE FROM session_tool_usage WHERE session_id = ?1",
        params![session.id.as_bytes().as_slice()],
    )?;
    for usage in &session.tool_usage {
        transaction.execute(
            "INSERT INTO session_tool_usage (\
                 session_id, tool, source, outcome, calls, duration_ms, tokens, latency\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session.id.as_bytes().as_slice(),
                usage.tool,
                usage.source,
                usage.outcome.storage_name(),
                to_i64(usage.calls, "session_tool_usage.calls")?,
                to_i64(usage.duration_ms, "session_tool_usage.duration_ms")?,
                to_i64(usage.tokens, "session_tool_usage.tokens")?,
                usage.latency.encode(),
            ],
        )?;
    }
    transaction.execute(
        "DELETE FROM session_uses WHERE session_id = ?1",
        params![session.id.as_bytes().as_slice()],
    )?;
    for used in &session.uses {
        transaction.execute(
            "INSERT INTO session_uses (session_id, kind, item, blocked_by) \
             VALUES (?1, ?2, ?3, coalesce(?4, ''))",
            params![
                session.id.as_bytes().as_slice(),
                used.kind,
                used.item,
                used.blocked_by.map(|space| space.to_string()),
            ],
        )?;
    }
    Ok(())
}

fn query_json_rows<T: DeserializeOwned + Send>(
    connection: &Connection,
    sql: &str,
    id: SessionId,
) -> Result<Vec<T>, SessionError> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let mut stored = Vec::new();
    while let Some(row) = rows.next()? {
        stored.push(row.get::<_, Vec<u8>>(0)?);
    }
    decode_payloads(stored, "payload")
}

/// A session's rich tool outputs, and the ids of those written by a build
/// whose output types this one no longer has.
struct StoredToolOutputs<T> {
    readable: Vec<(String, T)>,
    unreadable: Vec<String>,
    records: HashMap<String, ToolCallRecord>,
}

/// Unreadable outputs are left out rather than failing the session: the call
/// keeps its model-facing result in history, which is what is shown.
fn query_tool_outputs<T: DeserializeOwned + Send>(
    connection: &Connection,
    id: SessionId,
) -> Result<StoredToolOutputs<T>, SessionError> {
    let mut statement = connection.prepare(
        "SELECT tool_id, payload, record FROM tool_outputs WHERE session_id = ?1 \
         ORDER BY tool_id",
    )?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let mut keys = Vec::new();
    let mut stored = Vec::new();
    let mut records = HashMap::new();
    while let Some(row) = rows.next()? {
        let tool_id = row.get::<_, String>(0)?;
        stored.push(row.get::<_, Vec<u8>>(1)?);
        if let Some(record) = row.get::<_, Option<String>>(2)? {
            match serde_json::from_str(&record) {
                Ok(record) => {
                    records.insert(tool_id.clone(), record);
                }
                Err(error) => {
                    warn!(session_id = %id, tool_id, %error, "loading a tool call without the record this build cannot read");
                }
            }
        }
        keys.push(tool_id);
    }
    let decoded = decode_payloads_with(stored, "payload", decode_readable_payload::<T>)?;
    let mut outputs = StoredToolOutputs {
        readable: Vec::with_capacity(keys.len()),
        unreadable: Vec::new(),
        records,
    };
    for (tool_id, decoded) in keys.into_iter().zip(decoded) {
        match decoded {
            Ok(output) => outputs.readable.push((tool_id, output)),
            Err(error) => {
                warn!(session_id = %id, tool_id, error, "skipping a stored tool output this build cannot read");
                outputs.unreadable.push(tool_id);
            }
        }
    }
    Ok(outputs)
}

/// The outputs and records of the calls `tool_ids` names and of the calls nested in them,
/// whose ids extend theirs after a [`NESTED_CALL_SEPARATOR`], as [`query_tool_outputs`] reads
/// every call's.
fn query_tool_outputs_of<T: DeserializeOwned + Send>(
    connection: &Connection,
    id: SessionId,
    tool_ids: &[String],
) -> Result<StoredToolOutputs<T>, SessionError> {
    let mut statement = connection.prepare_cached(CALL_OUTPUTS_QUERY)?;
    let mut keys = Vec::new();
    let mut stored = Vec::new();
    let mut records = HashMap::new();
    for called in tool_ids {
        let mut rows = statement.query(params![
            id.as_bytes().as_slice(),
            called,
            NESTED_CALL_SEPARATOR,
            NESTED_CALL_END,
        ])?;
        while let Some(row) = rows.next()? {
            let tool_id = row.get::<_, String>(0)?;
            if let Some(record) = row.get::<_, Option<String>>(2)? {
                match serde_json::from_str(&record) {
                    Ok(record) => {
                        records.insert(tool_id.clone(), record);
                    }
                    Err(error) => {
                        warn!(session_id = %id, tool_id, %error, "showing a tool call without the record this build cannot read");
                    }
                }
            }
            stored.push(row.get::<_, Vec<u8>>(1)?);
            keys.push(tool_id);
        }
    }
    let decoded = decode_payloads_with(stored, "payload", decode_readable_payload::<T>)?;
    let mut outputs = StoredToolOutputs {
        readable: Vec::with_capacity(keys.len()),
        unreadable: Vec::new(),
        records,
    };
    for (tool_id, decoded) in keys.into_iter().zip(decoded) {
        match decoded {
            Ok(output) => outputs.readable.push((tool_id, output)),
            Err(error) => {
                warn!(session_id = %id, tool_id, error, "skipping a stored tool output this build cannot read");
                outputs.unreadable.push(tool_id);
            }
        }
    }
    Ok(outputs)
}

/// Every subagent's history in one pass, keyed by the stream that owns it.
/// Querying per stream gave each one its own decode, and a stream shorter than
/// the parallel threshold decodes on a single core, so a session made of many
/// small subagents paid serial cost for nearly all of its rows.
fn query_subagent_histories<T: DeserializeOwned + Send>(
    connection: &Connection,
    session_id: SessionId,
) -> Result<HashMap<String, Vec<T>>, SessionError> {
    let mut statement = connection.prepare(
        "SELECT subagent_id, payload FROM subagent_history_items \
         WHERE session_id = ?1 ORDER BY subagent_id, ordinal",
    )?;
    let mut rows = statement.query(params![session_id.as_bytes().as_slice()])?;
    let mut owners = Vec::new();
    let mut stored = Vec::new();
    while let Some(row) = rows.next()? {
        owners.push(row.get::<_, String>(0)?);
        stored.push(row.get::<_, Vec<u8>>(1)?);
    }
    let values = decode_payloads(stored, "subagent history payload")?;
    let mut histories: HashMap<String, Vec<T>> = HashMap::new();
    for (owner, value) in owners.into_iter().zip(values) {
        histories.entry(owner).or_default().push(value);
    }
    Ok(histories)
}

/// The histories of `streams`, one entry each, empty for a stream without
/// items, decoded in one batch as [`query_subagent_histories`] does.
fn query_stream_histories<T: DeserializeOwned + Send>(
    connection: &Connection,
    session_id: SessionId,
    streams: &[String],
) -> Result<Vec<(String, Vec<T>)>, SessionError> {
    let mut statement = connection.prepare_cached(
        "SELECT payload FROM subagent_history_items \
         WHERE session_id = ?1 AND subagent_id = ?2 ORDER BY ordinal",
    )?;
    let mut lengths = Vec::with_capacity(streams.len());
    let mut stored = Vec::new();
    for stream in streams {
        let mut rows = statement.query(params![session_id.as_bytes().as_slice(), stream])?;
        let start = stored.len();
        while let Some(row) = rows.next()? {
            stored.push(row.get::<_, Vec<u8>>(0)?);
        }
        lengths.push(stored.len() - start);
    }
    let mut values = decode_payloads(stored, "subagent history payload")?.into_iter();
    Ok(streams
        .iter()
        .zip(lengths)
        .map(|(stream, length)| (stream.clone(), values.by_ref().take(length).collect()))
        .collect())
}

/// The first column of every row `sql` selects for session `id`, which must
/// be a text key.
fn query_keys(
    connection: &Connection,
    sql: &str,
    id: SessionId,
) -> Result<BTreeSet<String>, SessionError> {
    let mut statement = connection.prepare_cached(sql)?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let mut keys = BTreeSet::new();
    while let Some(row) = rows.next()? {
        keys.insert(row.get::<_, String>(0)?);
    }
    Ok(keys)
}

/// How many history items each subagent stream with any holds, read from
/// the keys alone.
fn query_stream_lengths(
    connection: &Connection,
    id: SessionId,
) -> Result<HashMap<String, usize>, SessionError> {
    let mut statement = connection.prepare(
        "SELECT subagent_id, count(*) FROM subagent_history_items \
         WHERE session_id = ?1 GROUP BY subagent_id",
    )?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let mut lengths = HashMap::new();
    while let Some(row) = rows.next()? {
        lengths.insert(
            row.get::<_, String>(0)?,
            from_i64_usize(row.get(1)?, "subagent_history_items.count")?,
        );
    }
    Ok(lengths)
}

fn query_subagents(
    connection: &Connection,
    id: SessionId,
) -> Result<Vec<StoredSubagent>, SessionError> {
    let mut statement = connection.prepare(
        "SELECT tool_use_id, parent_tool_use_id, root_tool_use_id, name, model, outcome,\
                thinking, fast \
         FROM subagents WHERE session_id = ?1 ORDER BY ordinal",
    )?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        let stored_outcome: Option<String> = row.get(5)?;
        let outcome = match stored_outcome {
            None => StoredSubagentOutcome::Unknown,
            Some(value) => StoredSubagentOutcome::from_storage_name(&value).ok_or_else(|| {
                SessionError::CorruptDatabaseValue {
                    field: "subagents.outcome",
                    reason: value,
                }
            })?,
        };
        values.push(StoredSubagent {
            tool_use_id: row.get(0)?,
            parent_tool_use_id: row.get(1)?,
            root_tool_use_id: row.get(2)?,
            name: row.get(3)?,
            model: row.get(4)?,
            thinking: row.get(6)?,
            fast: row.get(7)?,
            outcome,
        });
    }
    Ok(values)
}

/// Usage is storage-owned and queryable across sessions. Nullable cost keeps
/// unpriced history distinct from a priced zero-dollar value.
fn replace_usage(
    transaction: &Transaction<'_>,
    table: &UsageTable,
    id: SessionId,
    usage: &HashMap<String, StoredTokenUsage>,
) -> Result<(), SessionError> {
    let UsageTable { name, key, fields } = table;
    let [input, output, cache_creation, cache_read] = fields;
    transaction.execute(
        &format!("DELETE FROM {name} WHERE session_id = ?1"),
        params![id.as_bytes().as_slice()],
    )?;
    let insert = format!(
        "INSERT INTO {name} (\
             session_id, {key}, input_tokens, output_tokens, cache_creation, cache_read, \
             cost, subscription_cost, no_cost_estimate\
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"
    );
    for (label, usage) in usage {
        transaction.execute(
            &insert,
            params![
                id.as_bytes().as_slice(),
                label,
                to_i64(usage.input, input)?,
                to_i64(usage.output, output)?,
                to_i64(usage.cache_creation, cache_creation)?,
                to_i64(usage.cache_read, cache_read)?,
                usage.cost,
                usage.subscription_cost,
                usage.no_cost_estimate,
            ],
        )?;
    }
    Ok(())
}

fn ranked_session_slices(usage: HashMap<String, StoredTokenUsage>) -> Vec<SessionSlice> {
    let spend = |usage: &StoredTokenUsage| {
        usage.cost.unwrap_or_default() + usage.subscription_cost.unwrap_or_default()
    };
    let mut rows: Vec<_> = usage.into_iter().collect();
    rows.sort_by(|(left_label, left), (right_label, right)| {
        spend(right)
            .total_cmp(&spend(left))
            .then_with(|| right.total().cmp(&left.total()))
            .then_with(|| left_label.cmp(right_label))
    });
    rows.into_iter()
        .map(|(label, usage)| SessionSlice {
            label,
            amounts: usage.into(),
        })
        .collect()
}

/// Where each session's spend counts: where the ledger last placed its
/// directory, so a session agrees with the rows that hold its spend, else
/// where the directory resolves now.
struct SessionPlaces(HashMap<String, Place>);

impl SessionPlaces {
    fn read(connection: &Connection) -> Result<Self, SessionError> {
        let mut statement = connection.prepare(
            "SELECT cwd, project, worktree, max(bucket_start) FROM usage_ledger GROUP BY cwd",
        )?;
        let places = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    Place {
                        project: row.get(1)?,
                        worktree: row.get(2)?,
                    },
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(Self(places))
    }

    fn of(&self, cwd: &str) -> Place {
        self.0
            .get(cwd)
            .cloned()
            .unwrap_or_else(|| usage_place::resolve(cwd))
    }
}

fn usage_identity(row: &Row<'_>, places: &SessionPlaces) -> Result<SessionIdentity, SessionError> {
    let cwd: String = row.get(2)?;
    let place = places.of(&cwd);
    Ok(SessionIdentity {
        id: id_from_row(row, 0)?,
        title: row.get(1)?,
        project: place.project,
        worktree: place.worktree,
        cwd,
        model: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn query_usage(
    connection: &Connection,
    table: &UsageTable,
    id: SessionId,
) -> Result<HashMap<String, StoredTokenUsage>, SessionError> {
    let UsageTable { name, key, fields } = table;
    let [input, output, cache_creation, cache_read] = fields;
    let mut statement = connection.prepare(&format!(
        "SELECT {key}, input_tokens, output_tokens, cache_creation, cache_read, cost, \
                subscription_cost, no_cost_estimate \
         FROM {name} WHERE session_id = ?1"
    ))?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let mut values = HashMap::new();
    while let Some(row) = rows.next()? {
        values.insert(
            row.get(0)?,
            StoredTokenUsage {
                input: from_i64(row.get(1)?, input)?,
                output: from_i64(row.get(2)?, output)?,
                cache_creation: from_i64(row.get(3)?, cache_creation)?,
                cache_read: from_i64(row.get(4)?, cache_read)?,
                cost: row.get(5)?,
                subscription_cost: row.get(6)?,
                no_cost_estimate: row.get(7)?,
            },
        );
    }
    Ok(values)
}

fn tool_bucket_from_row(row: &rusqlite::Row<'_>) -> Result<ToolBucket, SessionError> {
    let outcome: String = row.get(4)?;
    Ok(ToolBucket {
        bucket_start: row.get(0)?,
        tool: row.get(1)?,
        source: row.get(2)?,
        cwd: row.get(3)?,
        outcome: ToolOutcome::from_storage_name(&outcome).ok_or(
            SessionError::CorruptDatabaseValue {
                field: "tool_ledger.outcome",
                reason: outcome,
            },
        )?,
        calls: from_i64(row.get(5)?, "tool_ledger.calls")?,
        duration_ms: from_i64(row.get(6)?, "tool_ledger.duration_ms")?,
        tokens: from_i64(row.get(7)?, "tool_ledger.tokens")?,
        latency: Latency::decode(&row.get::<_, Vec<u8>>(8)?, TOOL_LEDGER_LATENCY)?,
    })
}

/// Adds one entry to whatever the bucket already holds. SQLite can sum the
/// counters on conflict but cannot add two histograms, so the existing one is
/// read and merged here, and the caller supplies the transaction that makes the
/// pair atomic.
pub(crate) fn merge_tool_bucket(
    connection: &Connection,
    entry: &ToolLedgerEntry,
) -> Result<(), SessionError> {
    let outcome = entry.outcome.storage_name();
    let stored: Option<Vec<u8>> = connection
        .query_row(
            "SELECT latency FROM tool_ledger \
             WHERE bucket_start = ?1 AND tool = ?2 AND source = ?3 AND cwd = ?4 AND outcome = ?5",
            params![
                entry.bucket_start,
                entry.tool,
                entry.source,
                entry.cwd,
                outcome
            ],
            |row| row.get(0),
        )
        .optional()?;
    let mut latency = match stored {
        Some(bytes) => Latency::decode(&bytes, TOOL_LEDGER_LATENCY)?,
        None => Latency::default(),
    };
    latency.merge(entry.latency);
    let place = usage_place::place(entry.cwd);
    connection.execute(
        "INSERT INTO tool_ledger (bucket_start, tool, source, cwd, outcome, calls, \
             duration_ms, tokens, latency, project, worktree) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
         ON CONFLICT(bucket_start, tool, source, cwd, outcome) \
         DO UPDATE SET \
             calls = calls + excluded.calls, \
             duration_ms = duration_ms + excluded.duration_ms, \
             tokens = tokens + excluded.tokens, \
             latency = excluded.latency",
        params![
            entry.bucket_start,
            entry.tool,
            entry.source,
            entry.cwd,
            outcome,
            to_i64(entry.calls, "tool_ledger.calls")?,
            to_i64(entry.duration_ms, "tool_ledger.duration_ms")?,
            to_i64(entry.tokens, "tool_ledger.tokens")?,
            latency.encode(),
            place.project,
            place.worktree,
        ],
    )?;
    Ok(())
}

fn query_tool_usage(
    connection: &Connection,
    id: SessionId,
) -> Result<Vec<StoredToolUsage>, SessionError> {
    let mut statement = connection.prepare(
        "SELECT tool, source, outcome, calls, duration_ms, tokens, latency \
         FROM session_tool_usage WHERE session_id = ?1 ORDER BY tool, source, outcome",
    )?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        let outcome: String = row.get(2)?;
        values.push(StoredToolUsage {
            tool: row.get(0)?,
            source: row.get(1)?,
            outcome: ToolOutcome::from_storage_name(&outcome).ok_or(
                SessionError::CorruptDatabaseValue {
                    field: "session_tool_usage.outcome",
                    reason: outcome,
                },
            )?,
            calls: from_i64(row.get(3)?, "session_tool_usage.calls")?,
            duration_ms: from_i64(row.get(4)?, "session_tool_usage.duration_ms")?,
            tokens: from_i64(row.get(5)?, "session_tool_usage.tokens")?,
            latency: Latency::decode(&row.get::<_, Vec<u8>>(6)?, SESSION_TOOL_LATENCY)?,
        });
    }
    Ok(values)
}

pub(crate) fn query_uses(
    connection: &Connection,
    id: SessionId,
) -> Result<BTreeSet<ItemUse>, SessionError> {
    let mut statement = connection.prepare_cached(
        "SELECT kind, item, nullif(blocked_by, '') FROM session_uses WHERE session_id = ?1",
    )?;
    let mut rows = statement.query(params![id.as_bytes().as_slice()])?;
    let mut uses = BTreeSet::new();
    while let Some(row) = rows.next()? {
        uses.insert(ItemUse {
            kind: row.get(0)?,
            item: row.get(1)?,
            blocked_by: row
                .get::<_, Option<String>>(2)?
                .map(|space| spaces::parse_space(&space))
                .transpose()?,
        });
    }
    Ok(uses)
}

pub(crate) fn id_from_row<K: IdKind>(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> Result<Id<K>, SessionError> {
    let bytes: Vec<u8> = row.get(index)?;
    id_from_bytes(&bytes, "id")
}

fn id_from_bytes<K: IdKind>(bytes: &[u8], field: &'static str) -> Result<Id<K>, SessionError> {
    let bytes: [u8; 16] = bytes
        .try_into()
        .map_err(|_| SessionError::CorruptDatabaseValue {
            field,
            reason: format!("expected 16 bytes, found {}", bytes.len()),
        })?;
    Ok(Id::from_bytes(bytes))
}

pub(crate) fn to_i64(value: impl TryInto<i64>, field: &'static str) -> Result<i64, SessionError> {
    value
        .try_into()
        .map_err(|_| SessionError::CorruptDatabaseValue {
            field,
            reason: "value exceeds SQLite integer range".into(),
        })
}

pub(crate) fn from_i64(value: i64, field: &'static str) -> Result<u64, SessionError> {
    u64::try_from(value).map_err(|_| SessionError::CorruptDatabaseValue {
        field,
        reason: value.to_string(),
    })
}

pub(crate) fn from_i64_usize(value: i64, field: &'static str) -> Result<usize, SessionError> {
    usize::try_from(value).map_err(|_| SessionError::CorruptDatabaseValue {
        field,
        reason: value.to_string(),
    })
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |metadata| metadata.len())
}

fn database_sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut sidecar = path.as_os_str().to_os_string();
    sidecar.push(suffix);
    sidecar.into()
}

fn database_sidecars_exist(
    path: &Path,
) -> Result<[bool; DATABASE_SIDECAR_SUFFIXES.len()], SessionError> {
    let mut exists = [false; DATABASE_SIDECAR_SUFFIXES.len()];
    for (exists, suffix) in exists.iter_mut().zip(DATABASE_SIDECAR_SUFFIXES) {
        *exists = match fs::symlink_metadata(database_sidecar(path, suffix)) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(StorageError::from(error).into()),
        };
    }
    Ok(exists)
}

fn immutable_database_uri(path: &Path) -> Result<String, SessionError> {
    #[cfg(unix)]
    let bytes = path.as_os_str().as_encoded_bytes();
    #[cfg(not(unix))]
    let bytes = path
        .to_str()
        .ok_or_else(|| {
            StorageError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                INVALID_SQLITE_URI_PATH,
            ))
        })?
        .as_bytes();
    let mut uri = String::from("file:");
    for &byte in bytes {
        uri.push('%');
        uri.push(char::from(
            URI_HEX_DIGITS[usize::from(byte) / URI_HEX_DIGITS.len()],
        ));
        uri.push(char::from(
            URI_HEX_DIGITS[usize::from(byte) % URI_HEX_DIGITS.len()],
        ));
    }
    uri.push_str("?mode=ro&immutable=1");
    Ok(uri)
}

fn is_pending_archive(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| name.starts_with(".pending-") && name.ends_with(".jsonl"))
}

fn pending_archive_is_stale(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .and_then(|modified| modified.elapsed().map_err(io::Error::other))
        .is_ok_and(|age| age >= PENDING_ARCHIVE_ORPHAN_GRACE)
}

fn pragma_u64(connection: &Connection, name: &str) -> Result<u64, SessionError> {
    let value: i64 = connection.pragma_query_value(None, name, |row| row.get(0))?;
    from_i64(value, "SQLite pragma")
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;
    #[cfg(unix)]
    use std::ffi::OsString;
    use std::ffi::{CStr, c_char, c_void};
    use std::fs::{self, TryLockError};
    use std::iter;
    #[cfg(target_os = "linux")]
    use std::mem;
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;
    #[cfg(target_os = "linux")]
    use std::os::unix::fs::symlink;
    use std::process;
    use std::ptr::null_mut;
    use std::rc::Rc;
    use std::sync::{Barrier, mpsc};

    use super::*;
    use crate::apps::{Principal as AppPrincipal, RunStart, SessionUse};
    use crate::automation::session_dir;
    use crate::autopilot::{DECISIONS_TABLE_V24, StoredAutopilotDecision};
    use crate::background::{JobPayload, ShellJobMetadata, TaskEvent, TaskRecord};
    use crate::backups::BACKUPS_DIR;
    use crate::board::{LinkKind, NewCard};
    use crate::history_search::{HistoryQuery, HistoryScope};
    use crate::hooks::{
        HookArming, HookFiringStatus, HookOrigin, HookTrigger, INTERRUPTED_BY_RELOCATION,
        NewHookFiring,
    };
    use crate::id::{AgentId, Item, RuleId, UUID_VARIANT_BYTE, UUID_VERSION_BYTE};
    use crate::mail_journal::{JournalStatus, MailJournal};
    use crate::memory_collections::{
        Collection, CollectionKind, CreatedBy, DEFAULT_COLLECTION, DEFAULT_DESCRIPTION,
    };
    use crate::memory_journal::{EntryOrigin, JournalChange, MemoryJournal};
    use crate::permission_state::{
        PermissionArgumentConstraint, PermissionExecutorKind, PermissionLifetime,
        PermissionResourceAccess, PermissionResourceConstraint, PermissionResourceKind,
        PermissionResourceSelector, PermissionRuleRecord, PermissionState, PermissionSubject,
        StructuredPermissionEffect, StructuredPermissionRule, read_inventory,
    };
    use crate::secrets::session_secrets_dir;
    use crate::sessions::change_stores::fake::{FakeStore, FakeStores, REFUSED};
    use crate::sessions::sweep::LEGACY_SNAPSHOT_DIRS;
    use crate::sessions::try_serve_lock;
    use crate::sessions::{
        PermissionMode, RecordCoverage, Session, StoredPeerControls, StoredSubagentOutcome,
        TitleSource,
    };
    use crate::shell_history::MAX_SHELL_EXECUTIONS;
    use crate::shell_runs::reading::{Call, encode, read};
    use crate::shell_runs::{RunOutcome, ShellRun, ShellRuns};
    use crate::state::{WorkspaceTabs, project_scope, read_workspace_tabs, write_workspace_tabs};
    use crate::tool_calls::Provenance;
    use crate::tool_outputs::ToolOutputStore;
    use crate::usage_ledger::BUCKET_SECONDS;
    use crate::workspace_binding::LOCAL_SOURCE;
    use rusqlite::config::DbConfig;
    use rusqlite::types::Value as SqlValue;
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    #[cfg(not(windows))]
    const CWD: &str = "/project";
    #[cfg(windows)]
    const CWD: &str = r"C:\project";
    /// Names a column that does not exist, which a lenient build reads as the string `missing`.
    const DOUBLE_QUOTED_STRING: &str = r#"SELECT "missing""#;
    const FTS3_TABLE: &str = "CREATE VIRTUAL TABLE unused USING fts3(body)";
    #[cfg(target_os = "linux")]
    const PROC_FD: &str = "/proc/self/fd";
    #[cfg(target_os = "linux")]
    const PROC_FDINFO: &str = "/proc/self/fdinfo";
    #[cfg(target_os = "linux")]
    const LOCK_PATH_ALIAS: &str = "lock-path-alias";
    #[cfg(target_os = "linux")]
    const POSIX_LOCK: &str = "POSIX";
    /// SQLite's `WALINDEX_LOCK_OFFSET` (120) plus `WAL_CKPT_LOCK` (1).
    #[cfg(target_os = "linux")]
    const WAL_CHECKPOINT_LOCK_BYTE: libc::off_t = 121;
    #[cfg(not(windows))]
    const MISSING_LEGACY_CWD: &str = "/definitely/missing/legacy/project";
    #[cfg(windows)]
    const MISSING_LEGACY_CWD: &str = r"C:\definitely\missing\legacy\project";
    const MODEL: &str = "test/model";
    const CHOSEN_NAME: &str = "peer_ci-watcher";
    const TITLE_NAME: &str = "peer_fix-login-bug";
    const SUBAGENT_THINKING: &str = "xhigh";
    const NEXT_GENERATION: &str = "next-generation";
    const ARTIFACT_NAME: &str = "artifact";
    const LARGE_OUTPUT_ID: &str = "large";
    /// The `#[error]` attribute takes a literal, so the key it names cannot be
    /// shared with this assertion any other way.
    const EAGER_LOAD_CONFIG_KEY: &str = "storage.max_eager_load_mb";
    const CEILING_REFUSED_AT_OR_BELOW: &str = "a session at or below the ceiling must still load";
    const CEILING_ADMITTED_ABOVE: &str = "a session above the ceiling must be refused";
    /// Repeats [`ARTIFACT_NAME`] into a message zstd stores in far less.
    const COMPRESSIBLE_REPEATS: usize = 64 * 1024;
    const REMEDY_MISSING: &str = "the refusal must name a way out of it";
    const FOREIGN_APPLICATION_ID: i64 = 1;
    const INITIALIZER_COUNT: usize = 2;
    const CREATOR_NEVER_LET_GO: &str = "the creator never let go of the database it created";
    /// The checks a runtime `initialize` makes right after its first refusal:
    /// it checks before the version read, the artifact lock and `BEGIN`, in
    /// that order, and again once an attempt is refused.
    const CHECK_AFTER_LOCK_REFUSAL: usize = 3;
    const CHECK_AFTER_WRITER_REFUSAL: usize = 4;
    const PERMISSION_PREVIOUS_SCHEMA: i64 = 7;
    const SMALL_OUTPUT_ID: &str = "small";
    const TOMBSTONES_TABLE: &str = "session_tombstones";
    const LEDGER_TABLE: &str = "usage_ledger";
    const TOOL_LEDGER_TABLE_NAME: &str = "tool_ledger";
    const TOOL_NAME: &str = "file_read";
    const TOOL_SOURCE: &str = "native";
    const TOOL_TOKENS: u32 = 120;
    const OUTCOME_SPLITS_ROWS: &str = "each outcome keeps a row of its own";
    const TOOL_HISTORY_OUTLIVES_SESSION: &str =
        "forgetting a transcript must not erase what the project did";
    const LISTING_INDEX: &str = "sessions_listing";
    const SPACE_INDEX: &str = "sessions_by_space";
    const MIGRATED_MATCHES_FRESH: &str =
        "a migrated database must end with exactly the schema a fresh one gets";
    const MIGRATION_KEEPS_TRANSCRIPTS: &str =
        "compressing the payload columns must carry every row across unchanged";
    const MIGRATION_RECLAIMS_FREELIST: &str =
        "a migration must return the pages its rewrite freed, not leave them in the file";
    const PAYLOAD_STORED_COMPRESSED: &str =
        "a stored payload must not be the plaintext it was written from";
    const BYTE_COUNT_IS_UNCOMPRESSED: &str =
        "byte_count must stay the uncompressed length that trim and the history bounds read";
    const COMPRESSION_PREVIOUS_SCHEMA: i64 = 9;
    const LEGACY_ZSTD_PAYLOAD: &str = r#"{"text":"saved session: café\nsaved session: café\nsaved session: café","is_error":false,"items":[1,2,3]}"#;
    const LEGACY_ZSTD_FRAME: &[u8] = &[
        40, 181, 47, 253, 32, 108, 85, 2, 0, 36, 4, 123, 34, 116, 101, 120, 116, 34, 58, 34, 115,
        97, 118, 101, 100, 32, 115, 101, 115, 115, 105, 111, 110, 58, 32, 99, 97, 102, 195, 169,
        92, 110, 34, 44, 34, 105, 115, 95, 101, 114, 114, 111, 114, 34, 58, 102, 97, 108, 115, 101,
        44, 34, 105, 116, 101, 109, 115, 34, 58, 91, 49, 44, 50, 44, 51, 93, 125, 1, 0, 79, 104,
        58, 1,
    ];
    const LEGACY_PAYLOAD_FIELD: &str = "legacy payload";
    const REQUEST_COLUMNS_PREVIOUS_SCHEMA: i64 = 10;
    const MIGRATION_KEEPS_SUBAGENTS: &str =
        "rebuilding the subagents table must carry every row across unchanged";
    const BACKUP_KEEPS_ORIGIN: &str =
        "the pre-migration backup must stay readable by the version that wrote it";
    const PARTIAL_MIGRATION: &str = "a failed step must leave a version some binary can open";
    const FRESH_IS_CURRENT: &str =
        "a fresh database must get the current schema without replaying migrations";
    const OLDER_SCHEMA_VERSION: i64 = -1;
    const NEWER_SCHEMA_VERSION: i64 = SCHEMA_VERSION + 1;
    const MIGRATION_KEEPS_SPEND: &str =
        "widening the ledger key must carry every recorded row across";
    const LEDGER_COST: f64 = 3.5;
    const TRIM_KEEPS_SMALL: &str = "trim must keep rich outputs at or below the threshold";
    const TRIM_DROPS_LARGE: &str = "trim must drop rich outputs above the threshold";
    const ARTIFACTS_REMOVED: &str = "trim must remove every artifact directory";
    const CHANGE_STORE_KEYS: [&str; 2] = ["workspace-key", "other-workspace-key"];
    const CHANGE_RECORD_DATA: &[u8] = b"change record";
    const STATS_COUNT_CHANGE_STORES: &str =
        "snapshot_bytes must count the change stores and no legacy snapshot directory";
    const RECORDS_BELONG_TO_NO_SESSION: &str =
        "change records are shared, so no session's artifacts may count them";
    const DELETE_QUEUES_RELEASE: &str = "deleting a session must queue the release of its records";
    const RELEASE_AWAITS_STORES: &str =
        "a release must stay pending while the process cannot reach the stores";
    const RELEASED: &str = "the release must drop the session's hold in every store, only";
    const TRIM_DROPS_COVERAGE: &str = "the transcript tier must not keep record coverage";
    const VERSION_UNCHANGED: &str = "mark_opened must not bump write_version";
    #[cfg(not(windows))]
    const RELOCATION_DESTINATION: &str = "/destination with spaces";
    #[cfg(windows)]
    const RELOCATION_DESTINATION: &str = r"C:\destination with spaces";
    const CONVERSATION_REVERT: &str = "{}";
    const FILE_REVERT: &str = r#"{"file_status":{}}"#;
    #[cfg(not(windows))]
    const RELOCATION_NESTED: &str = "/project/nested";
    #[cfg(windows)]
    const RELOCATION_NESTED: &str = r"C:\project\nested";
    const RELOCATION_DRAFT: &str = "draft with /project/reference";
    #[cfg(not(windows))]
    const RELOCATION_PLAN: &str = "/project/plan.md";
    #[cfg(windows)]
    const RELOCATION_PLAN: &str = r"C:\project\plan.md";
    const RELOCATION_FAILURE: &str = "injected relocation failure";
    const RELOCATION_STORE: &str = "source-workspace-key";
    const RELOCATION_FIRING: &str = "relocation-firing";
    const RELOCATION_HOOK_NAME: &str = "relocating-hook";
    const LEGACY_AUTOMATION: &str = "legacy-automation";
    const LEGACY_AUTOMATION_RUN: &str = "run_legacy-automation";
    const HOOKS_PREVIOUS_SCHEMA: i64 = 70;
    const APP_ACTIVITY_PREVIOUS_SCHEMA: i64 = 71;
    const NODE_IDS_PREVIOUS_SCHEMA: i64 = 72;
    const SPEED_SAMPLES_DOWNGRADE: &str =
        concat!(memory_collections_downgrade!(), speed_samples_downgrade!());
    const SPEED_SAMPLES_PREVIOUS_SCHEMA: i64 = 75;
    const APP_SESSION_USES_PREVIOUS_SCHEMA: i64 = 73;
    const MEMORY_COLLECTIONS_DOWNGRADE: &str = memory_collections_downgrade!();
    const MEMORY_COLLECTIONS_PREVIOUS_SCHEMA: i64 = 76;
    const USED_HERE_PREVIOUS_SCHEMA: i64 = 80;
    const EFFICIENCY_PREVIOUS_SCHEMA: i64 = peer_names::VERSION;
    const PROJECT_SCOPE: &str = "projects/abc";
    const WRITTEN_COLLECTION: &str = "work";
    const SHARED_COLLECTION: &str = "team";
    const ACCEPTED_COLLECTION: &str = "mirror";
    const HEADED_COLLECTION: &str = "headed";
    const ACCEPTING_HUB: &str = "node_38phrs88j1p40fz73ewyzqpehw";
    const MEMBER_NODE: &str = "node_38phrs88j1p40fz73ewyzqpehx";
    const BACKFILLED: &str = "every collection the journal or the sync knew must get a shared row \
         seen everywhere, and a project's own memory none";
    const PROJECT_REGISTRY_PREVIOUS_SCHEMA: i64 = 74;
    const APP_SESSION: &str = "01j2jxsb4pex5vsjsg42ctg1bz";
    const SESSION_RUNS_KEPT: &str =
        "a session's calls logged before schema 74 must still name it as using the app";
    const LEGACY_NODE: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const NODE_ID: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const OWN_NODE: &str = "self";
    const NODE_AGENT: &str = "agt_linked";
    const NODE_COLLECTION: &str = "notes";
    const NODE_SELECTIONS_KEY: &str = "accounts.active";
    const INSTALLED_APP: &str = "ticker";
    const PAUSED_TRIGGER: &str = "hourly";
    const APP_KEPT_AT_ZERO: &str =
        "an app installed before schema 72 must keep its row, its activity counted from zero";
    const AUTOMATION_TABLES_DROPPED: &str =
        "schema 71 must drop the automation tables and their script runs";
    const RELOCATION_DIGEST: &str =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const RELOCATION_HOOK_UNCHANGED: &str =
        "a relocation refused for a running firing must change nothing";
    const RELOCATION_SETTLES_HOOKS: &str =
        "a relocation must interrupt waiting firings and keep the binding armed";
    const EMPTY_JSON_OBJECT: &str = "{}";
    const LEDGER_PROVIDER: &str = "test/provider";
    const OTHER_LEDGER_PROVIDER: &str = "other/provider";
    const LEDGER_PROVIDER_ACCOUNT: &str = "work";
    const OTHER_LEDGER_PROVIDER_ACCOUNT: &str = "personal";
    const OTHER_LEDGER_MODEL: &str = "other/model";
    const REPAIR_FAILURE: &str = "injected permission repair failure";
    const OLD_REVIEW: &str = "old untyped review";
    const HISTORY_TIME_MS: u64 = 1_767_225_600_000;
    const HISTORY_UUID: u128 = 0x019b_76da_a800_7000_8000_0000_0000_0001;
    const HISTORY_SESSION_CAP: usize = 4;
    const HISTORY_LARGE_SESSION_ROWS: usize = HISTORY_SESSION_CAP * 8;
    const HISTORY_STREAM: &str = "history-stream";
    const CHILD_INVOCATION: &str = "child-invocation";
    const OTHER_CHILD_INVOCATION: &str = "other-child-invocation";
    const CHILD_TASK: &str = "child-task";
    const OTHER_CHILD_TASK: &str = "other-child-task";
    const WORKTREE_ORIGINS_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!(),
        mail_requests_downgrade!(),
        browser_profiles_downgrade!(),
        memory_downgrade!(),
        turn_invocations_downgrade!(),
        workflows_downgrade!(),
        worktree_origins_downgrade!()
    );
    const WORKTREE_ORIGINS_PREVIOUS_SCHEMA: i64 = 58;
    const MAIL_REQUESTS_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!(),
        mail_requests_downgrade!()
    );
    const MAIL_REQUESTS_PREVIOUS_SCHEMA: i64 = 63;
    const BROWSER_PROFILES_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!(),
        mail_requests_downgrade!(),
        browser_profiles_downgrade!()
    );
    const BROWSER_PROFILES_PREVIOUS_SCHEMA: i64 = 62;
    const CALL_STATE_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!()
    );
    const CALL_STATE_PREVIOUS_SCHEMA: i64 = 64;
    const LOCAL_SESSIONS_PREVIOUS_SCHEMA: i64 = 65;
    const APPS_PREVIOUS_SCHEMA: i64 = 69;
    const CREDENTIAL_TABLES_PREVIOUS_SCHEMA: i64 = 66;
    const USAGE_PLACE_PREVIOUS_SCHEMA: i64 = 68;
    const USAGE_PLACE_TABLES: [&str; 3] = ["usage_ledger", "tool_ledger", "cache_warm_episodes"];
    const USAGE_PLACE_NESTED: &str = "src";
    const OLD_ROWS_PLACED: &str =
        "a row recorded before schema 69 must be placed in its project and worktree";
    const PROVIDER_ACCOUNT_TABLES_PREVIOUS_SCHEMA: i64 = 84;
    const PROVIDER_ACCOUNT_TABLES: [&str; 4] = [
        "provider_account_health",
        "provider_account_switches",
        "usage_ledger",
        "cache_warm_episodes",
    ];
    const CREDENTIAL_TABLES: [&str; 4] = [
        "credential_health",
        "credential_switches",
        "usage_ledger",
        "cache_warm_episodes",
    ];
    const CREDENTIAL_ROWS_KEPT: &str = "renaming accounts to credentials must keep every row";
    const PROVIDER_ACCOUNT_ROWS_KEPT: &str =
        "renaming credentials to provider accounts and back must keep every row";
    const ENDPOINT_USAGE_PREVIOUS_SCHEMA: i64 = 86;
    const ENDPOINT_USAGE_FILED: &str =
        "an endpoint's spend must be filed under its class and name, and a provider's must stay";
    const ENDPOINT_USAGE_ADDED_UP: &str = "spend that meets under one key must add up";
    const ENDPOINT_USAGE_RESTORED: &str = "the downgrade must file every row as it was";
    /// `(provider, model, purpose, input)` ledger rows as schema 85 filed them,
    /// in the shapes real databases hold.
    const LEGACY_LEDGER: [(&str, &str, &str, i64); 7] = [
        ("anthropic", "claude", "chat", 1),
        ("decision", "decision-1", "decision", 2),
        ("ninfer", "decision-1", "decision", 3),
        ("openai", "gpt-6-luna", "decision", 4),
        ("openai", "gpt-6-luna", "chat", 5),
        ("chatgpt", "gpt-image", "image", 6),
        ("ninfer", "decision-1", "app", 7),
    ];
    const FILED_LEDGER: [(&str, &str, &str, i64); 7] = [
        ("anthropic", "claude", "chat", 1),
        ("decisions:decision", "decision-1", "decision", 2),
        ("decisions:ninfer", "decision-1", "app", 7),
        ("decisions:ninfer", "decision-1", "decision", 3),
        ("decisions:openai", "gpt-6-luna", "decision", 4),
        ("images:chatgpt", "gpt-image", "image", 6),
        ("openai", "gpt-6-luna", "chat", 5),
    ];
    /// A session's `(model, input)` keys as schema 85 filed them. The key
    /// `openai/gpt-6-luna` holds chat and decision spend alike.
    const LEGACY_MODEL_USAGE: [(&str, i64); 5] = [
        ("anthropic/claude", 1),
        ("chatgpt/gpt-image", 6),
        ("decision/decision-1", 2),
        ("ninfer/decision-1", 3),
        ("openai/gpt-6-luna", 4),
    ];
    const FILED_MODEL_USAGE: [(&str, i64); 5] = [
        ("anthropic/claude", 1),
        ("decisions:decision/decision-1", 2),
        ("decisions:ninfer/decision-1", 3),
        ("images:chatgpt/gpt-image", 6),
        ("openai/gpt-6-luna", 4),
    ];
    const REMOTE_WORKSPACE_SOURCE: &str = "https://workcell.example";
    /// A managed sandbox's binding named its provider's proxy endpoint.
    const SANDBOX_WORKSPACE_SOURCE: &str = "https://sandbox.example";
    const SEEDED_SESSION_TABLES: [&str; 7] = [
        "main_history_items",
        "saved_tool_outputs",
        "history_search_docs",
        "history_search_cursors",
        "background_tasks",
        "background_transcripts",
        "board_card_sessions",
    ];
    const SEARCHED_WORD: &str = "zephyr";
    const CARD_TITLE: &str = "card";
    const PLAN_ID: &str = "plan";
    const PLAN_PATH: &str = "plan.md";
    const RULE_OWNER: &str = "caudra";
    const RULE_CONTRACT: &str = "bash";
    const RULE_DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const CATCH_UP_BUDGET: Duration = Duration::from_secs(60);
    const REMOTE_SESSION_DELETED: &str =
        "a session bound to a remote workspace must go as a delete takes it";
    const SHARED_ROWS_KEPT: &str = "rows a delete leaves to other sessions must stay";
    const DELETED_TABS_CLOSED: &str = "a deleted session's tab must close and pass on its focus";
    const LOCAL_HISTORY_FOUND: &str =
        "history search must find the sessions that stay, and only them";
    const REVERT_HOLDER_KEPT: &str = "a local session must keep its pending revert";
    const PLAN_REF_DROPPED: &str = "a plan only a remote workspace held must go";
    const LOCAL_SESSIONS_KEPT: &str = "local and unbound sessions must stay";
    const REMOTE_RULES_DROPPED: &str =
        "rules naming a remote workspace must go, and every other rule stay";
    const RETIRED_STATE_DROPPED: &str = "remote asset trust and the last sandbox must go";
    const TRANSFER_VIEW_RESET: &str =
        "a workbench left on the Transfer view must open on the explorer";
    const OLD_CALL_KEPT: &str =
        "a call journaled before schema 65 must load as it was, uncharged and not started";
    const MEMORY_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!(),
        mail_requests_downgrade!(),
        browser_profiles_downgrade!(),
        memory_downgrade!()
    );
    const MEMORY_PREVIOUS_SCHEMA: i64 = 61;
    const BACKFILLED_THROUGH: &str =
        "a line built before schema 62 must know the entries written by then";
    const OLD_EDIT_KEPT: &str = "an edit stored before schema 62 must load with no operation";
    const OLD_ENTRY_KEPT: &str =
        "an entry stored before schema 62 must load with its body and no provenance";
    const OLD_RUN_KEPT: &str = "a run stored before schema 62 must load with empty counts";
    const MESSAGING_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!(),
        mail_requests_downgrade!(),
        browser_profiles_downgrade!(),
        memory_downgrade!(),
        turn_invocations_downgrade!(),
        workflows_downgrade!(),
        worktree_origins_downgrade!(),
        messaging_downgrade!()
    );
    const MESSAGING_PREVIOUS_SCHEMA: i64 = 57;
    const MESSAGING_TABLES: [&str; 4] = ["agents", "mail_queue", "mail_tokens", "commissions"];
    const PIN_ALIAS: &str = "ci-watcher";
    const PIN_ROUTE: &str = "sender-route";
    const PIN_CREATED_MS: i64 = 1_800_000_000_000;
    const JOURNAL_CURRENT: &str = "current";
    const JOURNAL_STALE: &str = "stale";
    const BOARD_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!(),
        mail_requests_downgrade!(),
        browser_profiles_downgrade!(),
        memory_downgrade!(),
        turn_invocations_downgrade!(),
        workflows_downgrade!(),
        worktree_origins_downgrade!(),
        messaging_downgrade!(),
        sessions_listing_downgrade!(),
        board_downgrade!()
    );
    const BOARD_PREVIOUS_SCHEMA: i64 = 54;
    const COMMIT_ORIGINS_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!(),
        mail_requests_downgrade!(),
        browser_profiles_downgrade!(),
        memory_downgrade!(),
        turn_invocations_downgrade!(),
        workflows_downgrade!(),
        worktree_origins_downgrade!(),
        messaging_downgrade!(),
        sessions_listing_downgrade!(),
        board_downgrade!(),
        commit_origins_downgrade!()
    );
    const COMMIT_ORIGINS_PREVIOUS_SCHEMA: i64 = 53;
    const TOOL_CALL_RECORD_DOWNGRADE: &str = concat!(
        memory_collections_downgrade!(),
        speed_samples_downgrade!(),
        project_registry_downgrade!(),
        app_session_uses_downgrade!(),
        app_activity_downgrade!(),
        hooks_downgrade!(),
        apps_downgrade!(),
        usage_place_downgrade!(),
        remote_content_downgrade!(),
        credential_tables_downgrade!(),
        local_sessions_downgrade!(),
        call_state_downgrade!(),
        mail_requests_downgrade!(),
        browser_profiles_downgrade!(),
        memory_downgrade!(),
        turn_invocations_downgrade!(),
        workflows_downgrade!(),
        worktree_origins_downgrade!(),
        messaging_downgrade!(),
        sessions_listing_downgrade!(),
        board_downgrade!(),
        commit_origins_downgrade!(),
        tool_call_record_downgrade!()
    );
    const TOOL_CALL_RECORD_PREVIOUS_SCHEMA: i64 = 52;
    const RECORDED_CALL: &str = "recorded-call";
    const TURN_MODEL: &str = "turn-model";
    const TURN_PROVIDER: &str = "turn-provider";
    const TURN_COST_USD: f64 = 0.25;
    const TURN_DURATION_MS: u64 = 1_500;
    const UNKNOWN_OUTCOME_RECORD: &str = r#"{"outcome":"outcome_of_a_later_build"}"#;
    const TURN_TOTALS_KEPT: &str = "a turn's totals must load as they were last saved";
    const SUBAGENT_TURN_KEPT: &str = "a subagent turn's totals must load as they were last saved, whatever rewinds the main conversation";
    const MAIN_TURNS_ONLY: &str = "the main conversation's turns must not hold a subagent's";
    const TURN_INVOCATIONS_PREVIOUS_SCHEMA: i64 = 60;
    const OLD_TURNS_ARE_MAIN: &str =
        "a turn stored before schema 61 must load as one of the main conversation";
    const DROPPED_TURN_FORGOTTEN: &str =
        "a rewind that drops a turn's items must drop the turn's stored totals";
    const OLD_TURN_HAS_NO_TOTALS: &str =
        "a turn stored before schema 53 must load with no totals made up for it";
    const UNREADABLE_RECORD_LOADS: &str = "a record this build cannot read must load as no record, keeping the session and the output";
    const RECORDED_DURATION_MS: u64 = 42;
    const RECORD_KEPT: &str = "a call's record must load as it was last saved";
    const OLD_CALL_HAS_NO_RECORD: &str =
        "a call stored before schema 53 must load with nothing recorded of it";
    const SESSION_ARRANGEMENT_DOWNGRADE: &str = session_arrangement_downgrade!();
    const SESSION_ARRANGEMENT_PREVIOUS_SCHEMA: i64 = 51;
    const RENAMED: &str = "renamed";
    const PINS_KEPT_NEWEST_FIRST: &str =
        "schema 52 must keep every pin, ordering the existing ones newest first";
    const WORKFLOWS_PREVIOUS_SCHEMA: i64 = 59;
    const CHECK_FAILED: &str = "CHECK constraint failed";
    const WORKFLOW_VALUES_REFUSED: &str = "schema 60 must refuse every value it dropped";
    const WORKFLOW_ROWS_DROPPED: &str =
        "schema 60 must drop every row this build cannot read and keep the rest";
    const SCRIPT_REPORTS_PREVIOUS_SCHEMA: i64 = 50;
    const SCRIPT_REPORTS_DOWNGRADE: &str = concat!(
        session_arrangement_downgrade!(),
        "DROP TABLE script_reports;"
    );
    const AUTOMATION_TABLES: [&str; 4] = [
        "automation_bindings",
        "automation_sources",
        "automation_firings",
        "automation_actions",
    ];
    const SCRIPT_RUN_STORES_PREVIOUS_SCHEMA: i64 = 47;
    const SCRIPT_RUN_STORE_COLUMNS: [&str; 2] = ["tool_use_id", "end_store"];
    const RUNNING_SCRIPT_RUN: &str = "run_running-before-48";
    const SCRIPT_RUN_START: &str = r#"{"seed":1}"#;
    macro_rules! script_runs_downgrade {
        () => {
            concat!(
                session_arrangement_downgrade!(),
                "DROP TABLE script_calls; DROP TABLE script_runs;"
            )
        };
    }
    const SCRIPT_RUNS_DOWNGRADE: &str = script_runs_downgrade!();
    const SCRIPT_RUNS_PREVIOUS_SCHEMA: i64 = 46;
    const SCRIPT_TABLES: [&str; 2] = ["script_runs", "script_calls"];
    macro_rules! memory_nudges_downgrade {
        () => {
            concat!(script_runs_downgrade!(), "DROP TABLE memory_nudges;")
        };
    }
    const MEMORY_NUDGES_DOWNGRADE: &str = memory_nudges_downgrade!();
    const MEMORY_NUDGES_PREVIOUS_SCHEMA: i64 = 45;
    macro_rules! session_scope_downgrade {
        () => {
            concat!(
                memory_nudges_downgrade!(),
                crate::automation::rebuild_bindings!(v44, "automation_bindings_v45"),
                crate::automation::rebuild_actions!(v44, "automation_actions_v45")
            )
        };
    }
    const SESSION_SCOPE_DOWNGRADE: &str = session_scope_downgrade!();
    const SESSION_SCOPE_PREVIOUS_SCHEMA: i64 = 44;
    macro_rules! shell_host_downgrade {
        () => {
            concat!(
                session_scope_downgrade!(),
                "ALTER TABLE shell_runs DROP COLUMN host;"
            )
        };
    }
    const SHELL_HOST_DOWNGRADE: &str = shell_host_downgrade!();
    const SHELL_HOST_PREVIOUS_SCHEMA: i64 = 42;
    const SHELL_HOST_COMMAND: &str = "cargo test";
    const SHELL_HOST_RECORDED_AT: i64 = 100;
    const SHELL_HOST_ELAPSED_MS: u64 = 500;
    const SHELL_HOST_PREDICTION: (u8, f64, i64) = (1, 0.75, 600);
    macro_rules! usage_no_cost_estimate_downgrade {
        () => {
            "ALTER TABLE model_usage DROP COLUMN no_cost_estimate; ALTER TABLE session_purpose_usage DROP COLUMN no_cost_estimate;"
        };
    }
    const USAGE_NO_COST_ESTIMATE_DOWNGRADE: &str =
        concat!(shell_host_downgrade!(), usage_no_cost_estimate_downgrade!());
    const USAGE_NO_COST_ESTIMATE_PREVIOUS_SCHEMA: i64 = 41;
    const LEGACY_DECISION_MODEL: &str = "decision/gpt-6-luna";
    const OPENAI_DECISION_MODEL: &str = "openai/gpt-6-luna";
    /// Drops what schema 41 added. Every downgrade below 41 runs it first.
    macro_rules! saved_tool_outputs_downgrade {
        () => {
            concat!(
                shell_host_downgrade!(),
                usage_no_cost_estimate_downgrade!(),
                "DROP TABLE saved_tool_outputs;"
            )
        };
    }
    const SAVED_TOOL_OUTPUTS_DOWNGRADE: &str = saved_tool_outputs_downgrade!();
    const SAVED_TOOL_OUTPUTS_PREVIOUS_SCHEMA: i64 = 40;
    /// Drops what schema 40 added. Every downgrade below 40 runs it first.
    macro_rules! screening_downgrade {
        () => {
            concat!(
                saved_tool_outputs_downgrade!(),
                "ALTER TABLE engine_decisions DROP COLUMN screening;"
            )
        };
    }
    const SCREENING_DOWNGRADE: &str = screening_downgrade!();
    const SCREENING_PREVIOUS_SCHEMA: i64 = 39;
    /// Drops what schema 39 added. Every downgrade below 39 runs it first.
    macro_rules! background_transcripts_downgrade {
        () => {
            concat!(screening_downgrade!(), "DROP TABLE background_transcripts;")
        };
    }
    const BACKGROUND_TRANSCRIPTS_DOWNGRADE: &str = background_transcripts_downgrade!();
    const BACKGROUND_TRANSCRIPTS_PREVIOUS_SCHEMA: i64 = 38;
    /// Puts the bindings back as schema 36 had them, before bundled scripts.
    /// Every downgrade below 37 runs it first.
    macro_rules! bundled_scope_downgrade {
        () => {
            concat!(
                background_transcripts_downgrade!(),
                crate::automation::rebuild_bindings!(v36, "automation_bindings_v37")
            )
        };
    }
    const BUNDLED_SCOPE_DOWNGRADE: &str = bundled_scope_downgrade!();
    const BUNDLED_SCOPE_PREVIOUS_SCHEMA: i64 = 36;
    const BACKGROUND_ARCHIVE_DOWNGRADE: &str = "DROP INDEX background_history; DROP INDEX background_task_version; DROP INDEX background_call_owner; DROP INDEX background_sequence; DROP INDEX background_generation; DROP INDEX background_task_history; DROP INDEX background_owner_history; ALTER TABLE background_tasks DROP COLUMN archived; ALTER TABLE background_tasks DROP COLUMN last_sequence;";
    const PURPOSE_USAGE_DOWNGRADE: &str = "DROP TABLE session_purpose_usage;";
    const PURPOSE_USAGE_PREVIOUS_SCHEMA: i64 = 25;
    const PURPOSE_TURN: StoredTokenUsage = StoredTokenUsage {
        input: 120,
        output: 30,
        cache_creation: 0,
        cache_read: 400,
        cost: Some(0.25),
        subscription_cost: None,
        no_cost_estimate: false,
    };
    const ENGINE_DECISIONS_DOWNGRADE: &str =
        "DROP TABLE session_purpose_usage; DROP TABLE engine_decisions;";
    const ENGINE_DECISIONS_PREVIOUS_SCHEMA: i64 = 24;
    /// Followed by [`crate::autopilot::DECISIONS_TABLE_V24`] in
    /// [`downgrade_autopilot_audit`], which every downgrade to schema 24, 25
    /// or 26 runs first.
    const AUTOPILOT_AUDIT_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs; \
         DROP TABLE goal_evaluations; DROP TABLE goals; \
         DROP TABLE autopilot_engagements; DROP TABLE autopilot_decisions;"
    );
    const AUTOPILOT_AUDIT_PREVIOUS_SCHEMA: i64 = 26;
    const GOAL_LOG_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs; DROP TABLE goal_evaluations; DROP TABLE goals;"
    );
    const GOAL_LOG_PREVIOUS_SCHEMA: i64 = 27;
    const HISTORY_SEARCH_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs;"
    );
    const HISTORY_SEARCH_PREVIOUS_SCHEMA: i64 = 28;
    const SOURCE_CODE_PREVIOUS_SCHEMA: i64 = 29;
    /// Followed by [`USAGE_LEDGER_BEFORE_PROVIDER_ACCOUNTS`] in [`downgrade_provider_accounts`].
    const PROVIDER_ACCOUNTS_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TABLE usage_ledger;"
    );
    const PROVIDER_ACCOUNTS_PREVIOUS_SCHEMA: i64 = 30;
    const CACHE_WARMING_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes;"
    );
    const CACHE_WARMING_PREVIOUS_SCHEMA: i64 = 31;
    const CALIBRATION_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration;"
    );
    const CALIBRATION_PREVIOUS_SCHEMA: i64 = 32;
    const LEARNING_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects;"
    );
    const LEARNING_PREVIOUS_SCHEMA: i64 = 33;
    const LEARNING_TRANSCRIPTS_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts;"
    );
    const LEARNING_TRANSCRIPTS_PREVIOUS_SCHEMA: i64 = 34;
    const SHELL_RUNS_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!()
    );
    const SHELL_RUNS_PREVIOUS_SCHEMA: i64 = 35;
    const SHELL_READINGS_PREVIOUS_SCHEMA: i64 = 37;
    const FEATURE_HASHES: &[u8] = &[0; 8];
    const MIGRATION_DROPS_FEATURE_ROWS: &str =
        "feature hashes cannot become readings, so schema 38 must drop every old row";
    const RETIRED_FEATURE: &str = "shell_duration";
    const KEPT_FEATURE: &str = "permission";
    /// The ledger as schema 30 left it, keyed without the account.
    const USAGE_LEDGER_BEFORE_PROVIDER_ACCOUNTS: &str = r#"
CREATE TABLE usage_ledger (
    bucket_start   INTEGER NOT NULL,
    provider       TEXT NOT NULL,
    model          TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    purpose        TEXT NOT NULL,
    ephemeral      INTEGER NOT NULL CHECK(ephemeral IN (0, 1)),
    subscription   INTEGER NOT NULL CHECK(subscription IN (0, 1)),
    input_tokens   INTEGER NOT NULL,
    output_tokens  INTEGER NOT NULL,
    cache_creation INTEGER NOT NULL,
    cache_read     INTEGER NOT NULL,
    cost           REAL NOT NULL,
    priced_turns   INTEGER NOT NULL,
    unpriced_turns INTEGER NOT NULL,
    PRIMARY KEY(bucket_start, provider, model, cwd, purpose, ephemeral, subscription)
) STRICT, WITHOUT ROWID;
"#;
    const MIGRATION_KEEPS_UNATTRIBUTED_SPEND: &str =
        "schema 31 must carry every ledger row across with the empty account";
    const PROVIDER_ACCOUNTS_SPLIT_LEDGER: &str = "two accounts on one key must keep a row each";
    const MIGRATION_RENAMES_SOURCE_CODE: &str =
        "schema 30 must move every stored code-graph tool name to its source-code name";
    const MIGRATION_KEEPS_RETIRED: &str = "a retired tool's rows must stay byte-identical";
    const MIGRATION_RESETS_HISTORY_INDEX: &str =
        "schema 30 must drop the history search index built from the old names";
    const AUDIT_SEQ: u64 = 7;
    const AUDIT_KIND: &str = "permission";
    const AUDIT_ACTION: &str = "allow";
    const AUDIT_SUBJECT: &str = "shell: cargo test";
    const AUDIT_REASON: &str = "reads the repo only";
    const AUDIT_AGENT: &str = "review";
    const AUDIT_TOOL_USE_ID: &str = "toolu_1";
    const AUDIT_HISTORY_LEN: usize = 12;
    const AUDIT_COST: f64 = 0.0125;
    const MIGRATION_KEEPS_DECISIONS: &str =
        "rebuilding the decision log must keep every row, with nothing new recorded on it";
    const AUTOPILOT_DECISIONS_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs; DROP TABLE goal_evaluations; DROP TABLE goals; DROP TABLE autopilot_engagements; DROP TABLE session_purpose_usage; DROP TABLE engine_decisions; DROP TABLE autopilot_decisions;"
    );
    const AUTOPILOT_DECISIONS_PREVIOUS_SCHEMA: i64 = 23;
    const MEMORY_JOURNAL_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs; DROP TABLE goal_evaluations; DROP TABLE goals; DROP TABLE autopilot_engagements; DROP TABLE session_purpose_usage; DROP TABLE engine_decisions; DROP TABLE autopilot_decisions; DROP TABLE memory_entries; DROP TABLE memory_nodes;"
    );
    const MEMORY_JOURNAL_PREVIOUS_SCHEMA: i64 = 22;
    const AUTOMATION_MESSAGING_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs; DROP TABLE goal_evaluations; DROP TABLE goals; DROP TABLE autopilot_engagements; DROP TABLE session_purpose_usage; DROP TABLE engine_decisions; DROP TABLE autopilot_decisions; DROP TABLE memory_entries; DROP TABLE memory_nodes; DROP TRIGGER group_work_state_changed; DROP TRIGGER group_work_insert_changed; DROP INDEX group_work_changed; ALTER TABLE group_work DROP COLUMN changed; DROP TABLE work_change_clock; DROP INDEX messages_publisher; ALTER TABLE messages DROP COLUMN sender_automation; ALTER TABLE automation_firings DROP COLUMN delivery;"
    );
    const AUTOMATION_MESSAGING_PREVIOUS_SCHEMA: i64 = 21;
    const AUTOMATIONS_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs; DROP TABLE goal_evaluations; DROP TABLE goals; DROP TABLE autopilot_engagements; DROP TABLE session_purpose_usage; DROP TABLE engine_decisions; DROP TABLE autopilot_decisions; DROP TABLE memory_entries; DROP TABLE memory_nodes; DROP TRIGGER group_work_state_changed; DROP TRIGGER group_work_insert_changed; DROP INDEX group_work_changed; ALTER TABLE group_work DROP COLUMN changed; DROP TABLE work_change_clock; DROP INDEX messages_publisher; ALTER TABLE messages DROP COLUMN sender_automation; DROP TABLE automation_actions; DROP TABLE automation_firings; DROP TABLE automation_sources; DROP TABLE automation_bindings;"
    );
    const AUTOMATIONS_PREVIOUS_SCHEMA: i64 = 20;
    const CONSUMER_GROUPS_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs; DROP TABLE goal_evaluations; DROP TABLE goals; DROP TABLE autopilot_engagements; DROP TABLE session_purpose_usage; DROP TABLE engine_decisions; DROP TABLE autopilot_decisions; DROP TABLE memory_entries; DROP TABLE memory_nodes; DROP TABLE automation_actions; DROP TABLE automation_firings; DROP TABLE automation_sources; DROP TABLE automation_bindings; DROP TABLE work_attempts; DROP TABLE group_work; DROP TABLE work_groups; DROP TABLE work_change_clock; DROP INDEX messages_publisher; ALTER TABLE messages DROP COLUMN sender_automation;"
    );
    const CONSUMER_GROUPS_PREVIOUS_SCHEMA: i64 = 19;
    const SHARED_REPOSITORIES_DOWNGRADE: &str = concat!(
        bundled_scope_downgrade!(),
        "DROP TABLE shell_runs;",
        shell_durations_tables!(),
        "DROP TABLE learning_transcripts; DROP TABLE learning_edits; DROP TABLE learning_runs; DROP TABLE learning_projects; DROP TABLE token_calibration; DROP TABLE cache_hit_baseline; DROP TABLE cache_warm_episodes; DROP TABLE account_switches; DROP TABLE account_health; DROP TRIGGER history_search_docs_gone; DROP TABLE history_search; DROP TABLE history_search_cursors; DROP TABLE history_search_docs; DROP TABLE goal_evaluations; DROP TABLE goals; DROP TABLE autopilot_engagements; DROP TABLE session_purpose_usage; DROP TABLE engine_decisions; DROP TABLE autopilot_decisions; DROP TABLE memory_entries; DROP TABLE memory_nodes; DROP TABLE automation_actions; DROP TABLE automation_firings; DROP TABLE automation_sources; DROP TABLE automation_bindings; DROP TABLE work_attempts; DROP TABLE group_work; DROP TABLE work_groups; DROP TABLE work_change_clock; DROP TABLE deliveries; DROP TABLE cursors; DROP TABLE messages; DROP TABLE message_history_revision; DROP TABLE decisions;"
    );
    const SHARED_REPOSITORIES_PREVIOUS_SCHEMA: i64 = 18;
    const OWNER_CHECKPOINT_PREVIOUS_SCHEMA: i64 = 13;
    const SHELL_INVOCATION: &str = "shell-invocation";
    const SHELL_TASK: &str = "tsk_shell-task";
    const SHELL_EVENT: &str = "shell-event";
    const INVALID_SHELL_EVENT: &str = "invalid-shell-event";
    const SHELL_COMMAND: &str = "printf checkpoint";
    const SHELL_OUTCOME: &str = "checkpoint";
    const SHELL_TIMEOUT_MS: u64 = 120_000;
    const CHECKPOINT_FAILURE: &str = "injected owner checkpoint failure";
    const UNRECOVERED_JOURNAL: &[u8] = b"pending rollback recovery";
    #[cfg(unix)]
    const URI_PATH_COMPONENT: &str = "file: space #%2F?mode=rw&immutable=0-é";
    #[cfg(unix)]
    const NON_UTF8_PATH_BYTE: u8 = 0xff;
    const SESSIONS_BEFORE_WORKSPACE_BINDING: &str = r#"
DROP INDEX sessions_workspace_updated;
ALTER TABLE sessions DROP COLUMN workspace_cursor_label;
ALTER TABLE sessions DROP COLUMN workspace_cursor;
ALTER TABLE sessions DROP COLUMN workspace_project;
ALTER TABLE sessions DROP COLUMN workspace_principal;
ALTER TABLE sessions DROP COLUMN workspace_authority;
ALTER TABLE sessions DROP COLUMN workspace_source;
ALTER TABLE sessions DROP COLUMN workspace_binding;
"#;

    fn sqlite_failure(code: c_int) -> SessionError {
        SqliteError::SqliteFailure(SqliteErrorCode::new(code), None).into()
    }

    #[test_case(Some(5), Some(12), [2, 3, 7, 8]; "committed")]
    #[test_case(Some(5), None, [2, 3, 15, 0]; "failed before commit")]
    #[test_case(None, None, [2, 18, 0, 0]; "never acquired")]
    fn write_phases_split_the_elapsed_time(
        acquired_ms: Option<u64>,
        committing_ms: Option<u64>,
        [prepare, wait, statements, commit]: [u64; 4],
    ) {
        const STARTED_MS: u64 = 2;
        const FINISHED_MS: u64 = 20;
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut timing = WriteTiming::start(SAVE_DELTA_OPERATION, None);
        timing.prepared = base;
        timing.started = at(STARTED_MS);
        timing.acquired = acquired_ms.map(at);
        timing.committing = committing_ms.map(at);
        let phases = timing.phases(at(FINISHED_MS));
        assert_eq!(
            phases,
            WritePhases {
                prepare: Duration::from_millis(prepare),
                wait: Duration::from_millis(wait),
                statements: Duration::from_millis(statements),
                commit: Duration::from_millis(commit),
            }
        );
        assert_eq!(
            phases.prepare + phases.wait + phases.hold(),
            Duration::from_millis(FINISHED_MS)
        );
    }

    #[test]
    fn sync_time_counts_each_commit_once() {
        const COMMIT: Duration = Duration::from_millis(20);
        take_sync_time();
        let committing = Instant::now().checked_sub(COMMIT).unwrap();
        let mut timing = WriteTiming::start(SAVE_DELTA_OPERATION, None);
        timing.acquired = Some(committing);
        timing.committing = Some(committing);
        drop(timing);
        assert!(take_sync_time() >= COMMIT);
        assert_eq!(take_sync_time(), Duration::ZERO);
    }

    #[test_case(ffi::SQLITE_BUSY; "busy")]
    #[test_case(ffi::SQLITE_BUSY_SNAPSHOT; "snapshot")]
    #[test_case(ffi::SQLITE_BUSY_RECOVERY; "recovery")]
    fn session_open_retry_recovers_typed_busy(code: c_int) {
        let events = RefCell::new(Vec::new());
        let progress = |event| events.borrow_mut().push(event);
        let retry = SessionOpenRetry::new(SessionId::generate(), &progress, &|| false);
        let started = Instant::now();
        let clock = Cell::new(started);
        let recovery = started + RUNTIME_CONTENTION_BUDGET / 2;
        retry
            .run_with_clock(
                SESSION_OPEN_MARK,
                || {
                    if clock.get() < recovery {
                        Err(sqlite_failure(code))
                    } else {
                        Ok(())
                    }
                },
                || clock.get(),
                |wait| clock.set(clock.get() + wait),
            )
            .unwrap();
        assert!(retry.waited.get() > BUSY_TIMEOUT);
        assert_eq!(
            events.borrow().first(),
            Some(&SessionOpenEvent::Waiting {
                operation: SESSION_OPEN_MARK,
                waited: Duration::ZERO,
                budget: RUNTIME_CONTENTION_BUDGET,
            })
        );
        assert_eq!(events.borrow().last(), Some(&SessionOpenEvent::Recovered));
        assert!(events.borrow().len() < retry.attempts.get());
    }

    #[test_case(ffi::SQLITE_LOCKED; "locked")]
    #[test_case(ffi::SQLITE_LOCKED_SHAREDCACHE; "shared_cache")]
    #[test_case(ffi::SQLITE_IOERR; "io_error")]
    #[test_case(ffi::SQLITE_CORRUPT; "corrupt")]
    #[test_case(ffi::SQLITE_READONLY; "read_only")]
    #[test_case(ffi::SQLITE_CONSTRAINT; "constraint")]
    fn session_open_retry_rejects_permanent_errors(code: c_int) {
        let retry = SessionOpenRetry::new(SessionId::generate(), &|_| unreachable!(), &|| false);
        let attempts = Cell::new(0);
        let result: Result<(), _> = retry.run_with_clock(
            SESSION_OPEN_READ,
            || {
                attempts.set(attempts.get() + 1);
                Err(sqlite_failure(code))
            },
            Instant::now,
            |_| unreachable!(),
        );
        assert!(matches!(result, Err(SessionError::Sqlite(error))
            if error.sqlite_error().unwrap().extended_code == code));
        assert_eq!(attempts.get(), 1);
        assert_eq!(retry.waited.get(), Duration::ZERO);
    }

    #[test]
    fn session_open_retry_budget_is_cumulative_and_excludes_loading() {
        let events = RefCell::new(Vec::new());
        let progress = |event| events.borrow_mut().push(event);
        let retry = SessionOpenRetry::new(SessionId::generate(), &progress, &|| false);
        let clock = Cell::new(Instant::now());
        let recovery = clock.get() + RUNTIME_CONTENTION_BUDGET / 2;
        retry
            .run_with_clock(
                SESSION_OPEN_CONNECTION,
                || {
                    if clock.get() < recovery {
                        Err(sqlite_failure(ffi::SQLITE_BUSY))
                    } else {
                        Ok(())
                    }
                },
                || clock.get(),
                |wait| clock.set(clock.get() + wait),
            )
            .unwrap();
        let setup_wait = retry.waited.get();
        clock.set(clock.get() + RUNTIME_CONTENTION_BUDGET * 2);
        retry
            .run_with_clock(
                SESSION_OPEN_READ,
                || {
                    clock.set(clock.get() + RUNTIME_CONTENTION_BUDGET * 2);
                    Ok(())
                },
                || clock.get(),
                |_| unreachable!(),
            )
            .unwrap();
        assert_eq!(retry.waited.get(), setup_wait);
        let result: Result<(), _> = retry.run_with_clock(
            SESSION_OPEN_MARK,
            || Err(sqlite_failure(ffi::SQLITE_BUSY_SNAPSHOT)),
            || clock.get(),
            |wait| clock.set(clock.get() + wait),
        );
        assert!(matches!(result, Err(SessionError::SessionOpenContention {
            operation: SESSION_OPEN_MARK, waited, source, ..
        }) if waited == retry.waited.get()
            && source.sqlite_error().unwrap().extended_code == ffi::SQLITE_BUSY_SNAPSHOT));
        assert!(retry.waited.get() > setup_wait);
        assert!(retry.waited.get() <= RUNTIME_CONTENTION_BUDGET);
        assert!(RUNTIME_CONTENTION_BUDGET - retry.waited.get() <= RUNTIME_MAX_BACKOFF);
        assert!(matches!(
            events.borrow().last(),
            Some(SessionOpenEvent::Waiting {
                operation: SESSION_OPEN_MARK,
                ..
            })
        ));
    }

    #[test_case(true; "before_attempt")]
    #[test_case(false; "after_busy")]
    fn session_open_retry_observes_cancellation(initially_cancelled: bool) {
        let cancelled = Cell::new(initially_cancelled);
        let is_cancelled = || cancelled.get();
        let progress = |_| cancelled.set(true);
        let retry = SessionOpenRetry::new(SessionId::generate(), &progress, &is_cancelled);
        let attempts = Cell::new(0);
        let result: Result<(), _> = retry.run_with_clock(
            SESSION_OPEN_MARK,
            || {
                attempts.set(attempts.get() + 1);
                Err(sqlite_failure(ffi::SQLITE_BUSY))
            },
            Instant::now,
            |_| unreachable!(),
        );
        assert!(matches!(
            result,
            Err(SessionError::SessionOpenCancelled {
                operation: SESSION_OPEN_MARK,
            })
        ));
        assert_eq!(attempts.get(), usize::from(!initially_cancelled));
    }

    #[test]
    fn session_open_waits_for_writer_without_reloading_payload_or_cursor() {
        let (_temp, state) = state_dir();
        let mut original = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        let saved = original.save(&session, None).unwrap();
        original
            .connection
            .execute("UPDATE sessions SET last_opened_at = 0", [])
            .unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (released_tx, released_rx) = mpsc::channel();
        thread::scope(|scope| {
            let writer_state = &state;
            scope.spawn(move || {
                let writer = SessionDatabase::open_state(writer_state).unwrap();
                let transaction =
                    Transaction::new_unchecked(&writer.connection, TransactionBehavior::Immediate)
                        .unwrap();
                ready_tx.send(()).unwrap();
                release_rx.recv_timeout(RUNTIME_CONTENTION_BUDGET).unwrap();
                transaction.rollback().unwrap();
                released_tx.send(()).unwrap();
            });
            ready_rx.recv_timeout(RUNTIME_CONTENTION_BUDGET).unwrap();
            let events = RefCell::new(Vec::new());
            let loaded = Cell::new(false);
            let progress = |event| {
                if matches!(event, SessionOpenEvent::Waiting { .. }) {
                    assert!(loaded.get());
                    assert!(matches!(
                        event,
                        SessionOpenEvent::Waiting {
                            operation: SESSION_OPEN_MARK,
                            ..
                        }
                    ));
                    release_tx.send(()).unwrap();
                    released_rx.recv_timeout(RUNTIME_CONTENTION_BUDGET).unwrap();
                }
                events.borrow_mut().push(event);
            };
            let retry = SessionOpenRetry::new(session.id, &progress, &|| false);
            let database = SessionDatabase::open_for_session(&state, &retry).unwrap();
            let (restored, cursor): (TestSession, _) = database
                .load_with_cursor_for_session(session.id, &retry)
                .unwrap();
            loaded.set(true);
            database
                .mark_opened_for_session(session.id, &retry)
                .unwrap();
            assert_eq!(restored.messages(), session.messages());
            assert_eq!(restored.updated_at, session.updated_at);
            assert_eq!(cursor.write_version(), saved.write_version());
            assert!(cursor.shares_lineage(&restored));
            assert_eq!(events.borrow().len(), 2);
            assert_eq!(events.borrow().last(), Some(&SessionOpenEvent::Recovered));
            let opened: i64 = database
                .connection
                .query_row("SELECT last_opened_at FROM sessions", [], |row| row.get(0))
                .unwrap();
            assert!(opened > 0);
        });
    }

    #[test]
    fn session_open_read_restarts_from_a_fresh_snapshot() {
        let (_temp, state) = state_dir();
        let mut writer = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        writer.save(&session, None).unwrap();
        let progress = |event| {
            if matches!(event, SessionOpenEvent::Waiting { .. }) {
                writer
                    .connection
                    .execute(
                        "UPDATE sessions SET title = ?1, write_version = write_version + 1",
                        [NEXT_GENERATION],
                    )
                    .unwrap();
            }
        };
        let retry = SessionOpenRetry::new(session.id, &progress, &|| false);
        let database = SessionDatabase::open_for_session(&state, &retry).unwrap();
        let attempts = Cell::new(0);
        let (restored, cursor): (TestSession, _) = database
            .session_read_transaction(&retry, |transaction| {
                attempts.set(attempts.get() + 1);
                let loaded = load_on(transaction, session.id, eager_load_limit())?;
                if attempts.get() == 1 {
                    Err(sqlite_failure(ffi::SQLITE_BUSY_SNAPSHOT))
                } else {
                    Ok(loaded)
                }
            })
            .unwrap();
        assert_eq!(attempts.get(), 2);
        assert_eq!(restored.title, NEXT_GENERATION);
        assert_eq!(restored.messages(), session.messages());
        assert_eq!(cursor.write_version(), 1);
        assert!(cursor.shares_lineage(&restored));
        assert!(database.connection.is_autocommit());
    }

    #[test]
    fn session_open_read_refuses_retry_after_rollback_failure() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(
            unsafe {
                ffi::sqlite3_set_authorizer(
                    database.connection.handle(),
                    Some(deny_rollback),
                    null_mut(),
                )
            },
            ffi::SQLITE_OK
        );
        let retry = SessionOpenRetry::new(SessionId::generate(), &|_| unreachable!(), &|| false);
        let result: Result<(), _> =
            database.session_read_transaction(&retry, |_| Err(sqlite_failure(ffi::SQLITE_BUSY)));
        assert!(matches!(
            result,
            Err(SessionError::SessionOpenRollback {
                operation: SESSION_OPEN_READ,
                ..
            })
        ));
        assert_eq!(retry.attempts.get(), 0);
        assert_eq!(
            unsafe { ffi::sqlite3_set_authorizer(database.connection.handle(), None, null_mut()) },
            ffi::SQLITE_OK
        );
        database.connection.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn session_open_cleanup_defers_busy_after_external_effects() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database.delete(session.id, Some(0)).unwrap();
        database
            .connection
            .execute("DELETE FROM cleanup_jobs WHERE kind != 'archive'", [])
            .unwrap();
        let artifact = state
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        fs::create_dir_all(&artifact).unwrap();
        fs::write(artifact.join(ARTIFACT_NAME), ARTIFACT_NAME).unwrap();
        let writer = SessionDatabase::open_state(&state).unwrap();
        let transaction =
            Transaction::new_unchecked(&writer.connection, TransactionBehavior::Immediate).unwrap();
        let retry = SessionOpenRetry::new(session.id, &|_| unreachable!(), &|| false);
        let mut opened = SessionDatabase::open_for_session(&state, &retry).unwrap();
        assert!(!artifact.exists());
        assert_eq!(opened.due_cleanup_jobs().unwrap(), 1);
        assert_eq!(retry.attempts.get(), 0);
        transaction.rollback().unwrap();
        assert_eq!(opened.process_cleanup_jobs().unwrap(), 1);
        assert_eq!(opened.due_cleanup_jobs().unwrap(), 0);
    }

    #[test]
    fn session_open_preserves_migration_blockers() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", OWNER_CHECKPOINT_PREVIOUS_SCHEMA)
            .unwrap();
        let retry = SessionOpenRetry::new(SessionId::generate(), &|_| unreachable!(), &|| false);
        assert!(matches!(
            SessionDatabase::open_for_session(&state, &retry),
            Err(SessionError::MigrationBlocked { .. })
        ));
        assert_eq!(retry.attempts.get(), 0);
    }

    #[test_case(ffi::SQLITE_BUSY; "busy")]
    #[test_case(ffi::SQLITE_BUSY_SNAPSHOT; "snapshot")]
    #[test_case(ffi::SQLITE_BUSY_RECOVERY; "recovery")]
    fn runtime_retry_recovers_typed_contention(code: c_int) {
        let retry = RuntimeRetry::new(None, &|| false);
        let clock = Cell::new(retry.started);
        let calls = Cell::new(0);
        let result = retry.run_with_clock(
            RUNTIME_CONNECTION_SETUP,
            || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err(sqlite_failure(code))
                } else {
                    Ok(())
                }
            },
            || clock.get(),
            |wait| clock.set(clock.get() + wait),
        );
        assert!(result.is_ok());
        assert_eq!(calls.get(), 2);
        assert_eq!(clock.get() - retry.started, RUNTIME_INITIAL_BACKOFF);
    }

    #[test_case(ffi::SQLITE_LOCKED; "locked")]
    #[test_case(ffi::SQLITE_LOCKED_SHAREDCACHE; "shared_cache")]
    #[test_case(ffi::SQLITE_IOERR; "io_error")]
    #[test_case(ffi::SQLITE_CORRUPT; "corrupt")]
    #[test_case(ffi::SQLITE_READONLY; "read_only")]
    #[test_case(ffi::SQLITE_CONSTRAINT; "constraint")]
    fn runtime_retry_refuses_permanent_sqlite_errors(code: c_int) {
        let retry = RuntimeRetry::new(None, &|| false);
        let calls = Cell::new(0);
        let result: Result<(), _> = retry.run_with_clock(
            RUNTIME_CONNECTION_SETUP,
            || {
                calls.set(calls.get() + 1);
                Err(sqlite_failure(code))
            },
            || retry.started,
            |_| unreachable!(),
        );
        assert!(
            matches!(result, Err(SessionError::Sqlite(error)) if error.sqlite_error().unwrap().extended_code == code)
        );
        assert_eq!(calls.get(), 1);
    }

    #[test_case(None; "total_budget")]
    #[test_case(Some(RUNTIME_MAX_BACKOFF); "caller_deadline")]
    fn runtime_retry_bounds_elapsed_time(shorter: Option<Duration>) {
        let mut retry = RuntimeRetry::new(None, &|| false);
        if let Some(duration) = shorter {
            retry.deadline = retry.started + duration;
        }
        let clock = Cell::new(retry.started);
        let result: Result<(), _> = retry.run_with_clock(
            RUNTIME_CONNECTION_SETUP,
            || Err(sqlite_failure(ffi::SQLITE_BUSY)),
            || clock.get(),
            |wait| {
                assert!(wait <= RUNTIME_MAX_BACKOFF);
                clock.set(clock.get() + wait);
            },
        );
        assert!(matches!(
            result,
            Err(SessionError::RuntimeContention { .. })
        ));
        assert!(clock.get() < retry.deadline);
        assert!(retry.deadline - clock.get() <= RUNTIME_MAX_BACKOFF);
        assert_eq!(
            retry.deadline - retry.started,
            shorter.unwrap_or(RUNTIME_CONTENTION_BUDGET)
        );
    }

    #[test]
    fn runtime_retry_recovers_beyond_old_time_and_attempt_limits() {
        let retry = RuntimeRetry::new(None, &|| false);
        let clock = Cell::new(retry.started);
        let recovery = retry.started + RUNTIME_CONTENTION_BUDGET / 2;
        retry
            .run_with_clock(
                RUNTIME_CONNECTION_SETUP,
                || {
                    if clock.get() < recovery {
                        Err(sqlite_failure(ffi::SQLITE_BUSY))
                    } else {
                        Ok(())
                    }
                },
                || clock.get(),
                |wait| clock.set(clock.get() + wait),
            )
            .unwrap();
        assert!(clock.get() - retry.started > BUSY_TIMEOUT);
        assert!(clock.get() < retry.deadline);
    }

    #[test]
    fn runtime_retry_shares_elapsed_budget_across_stages() {
        let retry = RuntimeRetry::new(None, &|| false);
        let clock = Cell::new(retry.started);
        let setup_end = retry.started + RUNTIME_CONTENTION_BUDGET / 2;
        retry
            .run_with_clock(
                RUNTIME_CONNECTION_SETUP,
                || {
                    if clock.get() < setup_end {
                        Err(sqlite_failure(ffi::SQLITE_BUSY))
                    } else {
                        Ok(())
                    }
                },
                || clock.get(),
                |wait| clock.set(clock.get() + wait),
            )
            .unwrap();
        let setup_attempts = retry.retries.get();
        let result: Result<(), _> = retry.run_with_clock(
            RUNTIME_OWNER_CHECKPOINT,
            || Err(sqlite_failure(ffi::SQLITE_BUSY)),
            || clock.get(),
            |wait| clock.set(clock.get() + wait),
        );
        assert!(matches!(
            result,
            Err(SessionError::RuntimeContention { operation: RUNTIME_OWNER_CHECKPOINT, attempts, elapsed, .. })
                if attempts > setup_attempts && elapsed < RUNTIME_CONTENTION_BUDGET
        ));
        assert!(retry.deadline - clock.get() <= RUNTIME_MAX_BACKOFF);
    }

    #[test]
    fn runtime_retry_counts_time_spent_in_attempt() {
        let retry = RuntimeRetry::new(None, &|| false);
        let clock = Cell::new(retry.started);
        let result: Result<(), _> = retry.run_with_clock(
            RUNTIME_CONNECTION_SETUP,
            || {
                clock.set(retry.deadline);
                Err(sqlite_failure(ffi::SQLITE_BUSY))
            },
            || clock.get(),
            |_| unreachable!(),
        );
        assert!(matches!(
            result,
            Err(SessionError::RuntimeContention { attempts: 1, .. })
        ));
    }

    #[test_case(false; "deadline_after_commit")]
    #[test_case(true; "cancellation_after_commit")]
    fn runtime_retry_preserves_committed_success(cancel: bool) {
        let cancelled = Cell::new(false);
        let is_cancelled = || cancelled.get();
        let retry = RuntimeRetry::new(None, &is_cancelled);
        let clock = Cell::new(retry.started);
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        retry.run_with_clock(
            RUNTIME_OWNER_CHECKPOINT,
            || {
                database.runtime_transaction(&retry, RUNTIME_OWNER_CHECKPOINT, None, |transaction| {
                    transaction.execute(
                        "INSERT INTO state(scope, key, value, updated_at) VALUES (?1, ?1, 'null', 0)",
                        params![ARTIFACT_NAME],
                    )?;
                    Ok(())
                })?;
                if cancel {
                    cancelled.set(true);
                } else {
                    clock.set(retry.deadline);
                }
                Ok(())
            },
            || clock.get(),
            |_| unreachable!(),
        ).unwrap();
        assert_eq!(
            database
                .state_get::<Value>(ARTIFACT_NAME, ARTIFACT_NAME)
                .unwrap(),
            Some(Value::Null)
        );
    }

    #[test_case(ffi::SQLITE_BUSY; "busy")]
    #[test_case(ffi::SQLITE_BUSY_SNAPSHOT; "snapshot")]
    fn runtime_transaction_rolls_back_before_retry(code: c_int) {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let retry = RuntimeRetry::new(None, &|| false);
        let attempts = Cell::new(0);
        database
            .runtime_transaction(&retry, RUNTIME_OWNER_CHECKPOINT, None, |transaction| {
                transaction.execute(
                    "INSERT INTO state(scope, key, value, updated_at) VALUES (?1, ?1, 'null', 0)",
                    params![ARTIFACT_NAME],
                )?;
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    return Err(sqlite_failure(code));
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(attempts.get(), 2);
        assert_eq!(
            database
                .state_get::<Value>(ARTIFACT_NAME, ARTIFACT_NAME)
                .unwrap(),
            Some(Value::Null)
        );
    }

    #[test_case(3, true ; "commits_once_the_writer_leaves")]
    #[test_case(usize::MAX, false ; "gives_up_after_the_budget_of_waiting")]
    fn maintenance_transaction_retries_contention_within_its_budget(busy: usize, commits: bool) {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let attempts = Cell::new(0);
        let waited = Cell::new(Duration::ZERO);

        let result = database.maintenance_transaction_waiting(
            RUNTIME_OWNER_CHECKPOINT,
            |transaction| {
                transaction.execute(
                    "INSERT INTO state(scope, key, value, updated_at) VALUES (?1, ?1, 'null', 0)",
                    params![ARTIFACT_NAME],
                )?;
                attempts.set(attempts.get() + 1);
                if attempts.get() <= busy {
                    return Err(sqlite_failure(ffi::SQLITE_BUSY));
                }
                Ok(())
            },
            |wait| waited.set(waited.get() + wait),
        );

        assert_eq!(result.is_ok(), commits, "{result:?}");
        assert!(waited.get() <= RUNTIME_CONTENTION_BUDGET);
        assert_eq!(
            database
                .state_get::<Value>(ARTIFACT_NAME, ARTIFACT_NAME)
                .unwrap(),
            commits.then_some(Value::Null)
        );
    }

    #[test]
    fn runtime_transaction_cancellation_before_commit_rolls_back() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let cancelled = Cell::new(false);
        let is_cancelled = || cancelled.get();
        let retry = RuntimeRetry::new(None, &is_cancelled);
        let result =
            database.runtime_transaction(&retry, RUNTIME_OWNER_CHECKPOINT, None, |transaction| {
                transaction.execute(
                    "INSERT INTO state(scope, key, value, updated_at) VALUES (?1, ?1, 'null', 0)",
                    params![ARTIFACT_NAME],
                )?;
                cancelled.set(true);
                Ok(())
            });
        assert!(matches!(
            result,
            Err(SessionError::RuntimeCancelled {
                operation: RUNTIME_OWNER_CHECKPOINT
            })
        ));
        assert_eq!(
            database
                .state_get::<Value>(ARTIFACT_NAME, ARTIFACT_NAME)
                .unwrap(),
            None
        );
        assert!(database.connection.is_autocommit());
    }

    #[test]
    fn runtime_transaction_retries_busy_commit_after_rollback() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .pragma_update(None, "journal_mode", "DELETE")
            .unwrap();
        let reader = Connection::open(database.path()).unwrap();
        let transaction = reader.unchecked_transaction().unwrap();
        transaction
            .query_row("SELECT count(*) FROM state", [], |_| Ok(()))
            .unwrap();
        let reader = RefCell::new(Some(transaction));
        let attempts = Cell::new(0);
        let cancelled = || {
            if attempts.get() == 1
                && database.connection.is_autocommit()
                && let Some(transaction) = reader.borrow_mut().take()
            {
                transaction.rollback().unwrap();
            }
            false
        };
        let retry = RuntimeRetry::new(None, &cancelled);
        database
            .runtime_transaction(&retry, RUNTIME_OWNER_CHECKPOINT, None, |transaction| {
                attempts.set(attempts.get() + 1);
                transaction.execute(
                    "INSERT INTO state(scope, key, value, updated_at) VALUES (?1, ?1, 'null', 0)",
                    params![ARTIFACT_NAME],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(attempts.get(), 2);
        assert!(reader.borrow().is_none());
        assert_eq!(
            database
                .state_get::<Value>(ARTIFACT_NAME, ARTIFACT_NAME)
                .unwrap(),
            Some(Value::Null)
        );
    }

    unsafe extern "C" fn deny_rollback(
        _: *mut c_void,
        action: c_int,
        operation: *const c_char,
        _: *const c_char,
        _: *const c_char,
        _: *const c_char,
    ) -> c_int {
        if action == ffi::SQLITE_TRANSACTION
            && !operation.is_null()
            && unsafe { CStr::from_ptr(operation) } == c"ROLLBACK"
        {
            ffi::SQLITE_DENY
        } else {
            ffi::SQLITE_OK
        }
    }

    #[test]
    fn runtime_transaction_refuses_retry_when_rollback_fails() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(
            unsafe {
                ffi::sqlite3_set_authorizer(
                    database.connection.handle(),
                    Some(deny_rollback),
                    null_mut(),
                )
            },
            ffi::SQLITE_OK
        );
        let retry = RuntimeRetry::new(None, &|| false);
        let attempts = Cell::new(0);
        let result: Result<(), _> =
            database.runtime_transaction(&retry, RUNTIME_OWNER_CHECKPOINT, None, |transaction| {
                attempts.set(attempts.get() + 1);
                transaction.execute(
                    "INSERT INTO state(scope, key, value, updated_at) VALUES (?1, ?1, 'null', 0)",
                    params![ARTIFACT_NAME],
                )?;
                Err(sqlite_failure(ffi::SQLITE_BUSY))
            });
        assert_eq!(
            unsafe { ffi::sqlite3_set_authorizer(database.connection.handle(), None, null_mut()) },
            ffi::SQLITE_OK
        );
        assert!(matches!(
            result,
            Err(SessionError::RuntimeRollback {
                operation: RUNTIME_OWNER_CHECKPOINT,
                ..
            })
        ));
        assert_eq!(attempts.get(), 1);
        assert_eq!(retry.retries.get(), 0);
        assert!(!database.connection.is_autocommit());
        database.connection.execute_batch("ROLLBACK").unwrap();
        assert_eq!(
            database
                .state_get::<Value>(ARTIFACT_NAME, ARTIFACT_NAME)
                .unwrap(),
            None
        );
    }

    #[test_case(false; "before_attempt")]
    #[test_case(true; "during_backoff")]
    fn runtime_retry_honors_cancellation(during_backoff: bool) {
        let cancelled = Cell::new(!during_backoff);
        let is_cancelled = || cancelled.get();
        let retry = RuntimeRetry::new(None, &is_cancelled);
        let calls = Cell::new(0);
        let result: Result<(), _> = retry.run_with_clock(
            RUNTIME_CONNECTION_SETUP,
            || {
                calls.set(calls.get() + 1);
                Err(sqlite_failure(ffi::SQLITE_BUSY))
            },
            || retry.started,
            |_| cancelled.set(true),
        );
        assert!(matches!(result, Err(SessionError::RuntimeCancelled { .. })));
        assert_eq!(calls.get(), usize::from(during_backoff));
    }

    #[test]
    fn runtime_retry_refuses_expired_deadline_and_domain_errors() {
        let retry = RuntimeRetry::new(Some(Instant::now()), &|| false);
        let result: Result<(), _> = retry.run(RUNTIME_CONNECTION_SETUP, || unreachable!());
        assert!(matches!(result, Err(SessionError::RuntimeDeadline { .. })));
        let retry = RuntimeRetry::new(None, &|| false);
        let result: Result<(), _> = retry.run_with_clock(
            RUNTIME_CONNECTION_SETUP,
            || Err(SessionError::WorkspaceIdentityImmutable),
            || retry.started,
            |_| unreachable!(),
        );
        assert!(matches!(
            result,
            Err(SessionError::WorkspaceIdentityImmutable)
        ));
    }

    #[test]
    fn runtime_open_under_writer_leaves_maintenance_pending() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let removed_session = TestSession::new(MODEL, CWD);
        database.save(&removed_session, None).unwrap();
        let removed = removed_session.id;
        let artifact = state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(removed.to_string());
        fs::create_dir_all(&artifact).unwrap();
        fs::write(artifact.join(ARTIFACT_NAME), ARTIFACT_NAME).unwrap();
        database.delete(removed, Some(0)).unwrap();
        let transaction = database.connection.unchecked_transaction().unwrap();
        transaction.execute(
            "INSERT INTO pending_archives (session_id, expected_write_version, pending_name, byte_count) VALUES (?1, 0, ?2, 0)",
            params![session.id.as_bytes().as_slice(), ARTIFACT_NAME],
        ).unwrap();
        transaction.commit().unwrap();
        let writer =
            Transaction::new_unchecked(&database.connection, TransactionBehavior::Immediate)
                .unwrap();
        let retry = RuntimeRetry::new(None, &|| false);
        let runtime = SessionDatabase::open_runtime(&state_dir, &retry).unwrap();
        assert!(
            !runtime
                .task_identity_exists_runtime(session.id, ARTIFACT_NAME, &retry)
                .unwrap()
        );
        assert!(runtime.due_cleanup_jobs().unwrap() > 0);
        let pending: i64 = runtime
            .connection
            .query_row("SELECT count(*) FROM pending_archives", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(pending, 1);
        assert!(artifact.join(ARTIFACT_NAME).exists());
        writer.rollback().unwrap();
        drop(runtime);
        drop(database);
        let maintained = SessionDatabase::open(&state_dir).unwrap();
        assert_eq!(maintained.due_cleanup_jobs().unwrap(), 0);
        assert!(!artifact.exists());
    }

    /// Another opener initializing the database holds the artifact lock until
    /// the schema is current; a runtime opener waits for it to let go.
    #[test_case(true; "initializer_lets_go")]
    #[test_case(false; "cancelled_while_initializer_holds_on")]
    fn runtime_initialization_waits_for_concurrent_initializer(initializer_lets_go: bool) {
        let (_temp, state) = state_dir();
        let mut connection = Connection::open(state.path().join(SESSIONS_DB_FILE)).unwrap();
        connection.busy_timeout(Duration::ZERO).unwrap();
        let initializer = RefCell::new(Some(lock_session_artifacts(&state).unwrap()));
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            let refused = checks.get() == CHECK_AFTER_LOCK_REFUSAL;
            if refused && initializer_lets_go {
                initializer.borrow_mut().take().unwrap();
            }
            refused && !initializer_lets_go
        };
        let retry = RuntimeRetry::new(None, &cancelled);

        let initialized = initialize(&mut connection, &state, Some(&retry));

        assert_eq!(retry.retries.get(), 1);
        if initializer_lets_go {
            initialized.unwrap();
            verify_current_schema(&connection).unwrap();
        } else {
            assert!(matches!(
                initialized,
                Err(SessionError::RuntimeCancelled { .. })
            ));
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(version, 0);
        }
    }

    #[test]
    fn runtime_initialization_retries_sqlite_writer() {
        let (_temp, state) = state_dir();
        let path = state.path().join(SESSIONS_DB_FILE);
        let mut connection = Connection::open(&path).unwrap();
        connection.busy_timeout(Duration::ZERO).unwrap();
        let writer = Connection::open(&path).unwrap();
        let writer = RefCell::new(Some(
            Transaction::new_unchecked(&writer, TransactionBehavior::Immediate).unwrap(),
        ));
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            if checks.get() == CHECK_AFTER_WRITER_REFUSAL {
                writer.borrow_mut().take().unwrap().rollback().unwrap();
            }
            false
        };
        let retry = RuntimeRetry::new(None, &cancelled);
        initialize(&mut connection, &state, Some(&retry)).unwrap();
        assert!(writer.borrow().is_none());
        assert_eq!(retry.retries.get(), 1);
        verify_current_schema(&connection).unwrap();
    }

    /// A reader that opens the database the moment its creator lets go of it,
    /// and stays, leaves the creator nothing to wait for or fail on.
    #[test_case(Duration::ZERO ; "runtime_creator")]
    #[test_case(BUSY_TIMEOUT ; "ordinary_creator")]
    fn a_reader_arriving_as_the_creator_lets_go_cannot_fail_creation(busy: Duration) {
        let (_temp, state) = state_dir();
        let path = state.path().join(SESSIONS_DB_FILE);
        let mut creator = Connection::open(&path).unwrap();
        creator.busy_timeout(busy).unwrap();
        let reader = Rc::new(RefCell::new(None));
        CREATOR_LET_GO.set(Some(Box::new({
            let reader = Rc::clone(&reader);
            move || {
                let opened = Connection::open(&path).unwrap();
                opened.execute_batch("BEGIN").unwrap();
                opened
                    .query_row("SELECT count(*) FROM sqlite_master", [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .unwrap();
                *reader.borrow_mut() = Some(opened);
            }
        })));
        let retry = RuntimeRetry::new(None, &|| false);

        let created = initialize(&mut creator, &state, busy.is_zero().then_some(&retry));

        assert!(reader.borrow().is_some(), "{CREATOR_NEVER_LET_GO}");
        created.unwrap();
        verify_current_schema(&creator).unwrap();
        CREATOR_LET_GO.take();
    }

    #[test]
    fn runtime_open_does_not_retry_migration_blockers() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", OWNER_CHECKPOINT_PREVIOUS_SCHEMA)
            .unwrap();
        let retry = RuntimeRetry::new(None, &|| false);
        assert!(matches!(
            SessionDatabase::open_runtime(&state_dir, &retry),
            Err(SessionError::MigrationBlocked { .. })
        ));
        assert_eq!(retry.retries.get(), 0);
    }

    #[test]
    fn runtime_open_refuses_unbounded_migration() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", OWNER_CHECKPOINT_PREVIOUS_SCHEMA)
            .unwrap();
        let path = database.path();
        drop(database);
        let retry = RuntimeRetry::new(None, &|| false);
        assert!(matches!(
            SessionDatabase::open_runtime(&state, &retry),
            Err(SessionError::RuntimeMigrationRequired {
                found: OWNER_CHECKPOINT_PREVIOUS_SCHEMA,
                supported: SCHEMA_VERSION,
            })
        ));
        let connection = Connection::open(path).unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, OWNER_CHECKPOINT_PREVIOUS_SCHEMA);
        assert_eq!(retry.retries.get(), 0);
    }

    #[test]
    fn journal_mode_transition_requires_reader_release() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        database.connection.busy_timeout(Duration::ZERO).unwrap();
        database
            .connection
            .pragma_update(None, "journal_mode", "DELETE")
            .unwrap();
        let reader = Connection::open(database.path()).unwrap();
        let transaction = reader.unchecked_transaction().unwrap();
        transaction
            .query_row("SELECT count(*) FROM state", [], |_| Ok(()))
            .unwrap();
        assert!(
            matches!(configure_current_schema(&database.connection), Err(SessionError::Sqlite(error)) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy))
        );
        let reader = RefCell::new(Some(transaction));
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                reader.borrow_mut().take().unwrap().rollback().unwrap();
            }
            false
        };
        let retry = RuntimeRetry::new(None, &cancelled);
        retry
            .run(RUNTIME_CONNECTION_SETUP, || {
                configure_current_schema(&database.connection)
            })
            .unwrap();
        assert!(reader.borrow().is_none());
        assert_eq!(retry.retries.get(), 1);
        let mode: String = database
            .connection
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn immediate_transaction_prevents_stale_snapshot_upgrade() {
        let (_temp, state_dir) = state_dir();
        let first = SessionDatabase::open(&state_dir).unwrap();
        let second = SessionDatabase::open_state(&state_dir).unwrap();
        first.connection.busy_timeout(Duration::ZERO).unwrap();
        second.connection.busy_timeout(Duration::ZERO).unwrap();
        let stale = first.connection.unchecked_transaction().unwrap();
        stale
            .query_row("SELECT count(*) FROM state", [], |_| Ok(()))
            .unwrap();
        second
            .connection
            .execute(
                "INSERT INTO state(scope, key, value, updated_at) VALUES (?1, ?1, 'null', 0)",
                params![ARTIFACT_NAME],
            )
            .unwrap();
        let failure = stale.execute("DELETE FROM state", []).unwrap_err();
        assert_eq!(
            failure.sqlite_error().unwrap().extended_code,
            ffi::SQLITE_BUSY_SNAPSHOT
        );
        stale.rollback().unwrap();
        let immediate =
            Transaction::new_unchecked(&first.connection, TransactionBehavior::Immediate).unwrap();
        immediate
            .query_row("SELECT count(*) FROM state", [], |_| Ok(()))
            .unwrap();
        let failure = second
            .connection
            .execute("DELETE FROM state", [])
            .unwrap_err();
        assert_eq!(
            failure.sqlite_error().unwrap().extended_code,
            ffi::SQLITE_BUSY
        );
        immediate.execute("DELETE FROM state", []).unwrap();
        immediate.commit().unwrap();
    }
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    struct TestMessage(String);

    impl TitleSource for TestMessage {
        fn first_user_text(&self) -> Option<&str> {
            Some(&self.0)
        }

        fn turn(&self) -> Option<MessageId> {
            self.0.parse().ok()
        }
    }

    type TestSession = Session<TestMessage, Value, Value>;

    pub(super) fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, state_dir)
    }

    fn checkpoint_shell_record(owner: JobOwner) -> TaskRecord {
        TaskRecord {
            payload: JobPayload::Shell(ShellJobMetadata {
                call_id: SHELL_INVOCATION.into(),
                root_call_id: SHELL_INVOCATION.into(),
                command: SHELL_COMMAND.into(),
                workdir: CWD.into(),
                timeout_ms: SHELL_TIMEOUT_MS,
                mode: "build".into(),
                eta: None,
            }),
            owner,
            created_at: 1,
            updated_at: 1,
            sequence: 1,
            task_id: SHELL_TASK.into(),
            invocation_id: SHELL_INVOCATION.into(),
            root_call_id: SHELL_INVOCATION.into(),
            generation: 1,
            state: "succeeded".into(),
            background: true,
            receipt_accepted: true,
            mode: "build".into(),
            request: json!({}),
            outcome: Some(json!({"success": true})),
            output_ref: None,
            spec: Value::Null,
            events: vec![TaskEvent {
                sequence: 2,
                event_id: SHELL_EVENT.into(),
                call_id: SHELL_INVOCATION.into(),
                body: SHELL_OUTCOME.into(),
                terminal: true,
                accepted: false,
                suppressed: false,
                wait_nudge: false,
            }],
        }
    }

    fn checkpoint_shell_message(event: &str) -> Value {
        json!({
            "text": SHELL_OUTCOME,
            "task_event": {"task_id": SHELL_TASK, "invocation_id": SHELL_INVOCATION, "event_id": event}
        })
    }

    #[test_case(false; "eventual_checkpoint")]
    #[test_case(true; "cancelled_checkpoint")]
    fn runtime_owner_checkpoint_retries_writer_contention(cancel: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        let cursor = database.save(&session, None).unwrap();
        database
            .save_background_task(
                session.id,
                &checkpoint_shell_record(JobOwner::Child {
                    invocation_id: CHILD_INVOCATION.into(),
                }),
            )
            .unwrap();
        let previous = vec![json!(OLD_REVIEW)];
        database
            .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &previous)
            .unwrap();
        let writer = SessionDatabase::open_state(&state).unwrap();
        let writer = RefCell::new(Some(
            Transaction::new_unchecked(&writer.connection, TransactionBehavior::Immediate).unwrap(),
        ));
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 && !cancel {
                writer.borrow_mut().take().unwrap().rollback().unwrap();
            }
            cancel && checks.get() >= 2
        };
        let retry = RuntimeRetry::new(None, &cancelled);
        let messages = vec![checkpoint_shell_message(SHELL_EVENT)];
        let result = database.checkpoint_job_owner_runtime(
            session.id,
            CHILD_INVOCATION,
            CHILD_TASK,
            &messages,
            &retry,
        );
        if cancel {
            assert!(matches!(
                result,
                Err(SessionError::RuntimeCancelled {
                    operation: RUNTIME_OWNER_CHECKPOINT
                })
            ));
            writer.borrow_mut().take().unwrap().rollback().unwrap();
        } else {
            result.unwrap();
        }
        assert_eq!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap(),
            Some(if cancel { previous } else { messages })
        );
        assert_eq!(
            database
                .background_event_accepted(session.id, SHELL_EVENT)
                .unwrap(),
            !cancel
        );
        assert_eq!(
            database.write_version(session.id).unwrap(),
            Some(cursor.write_version())
        );
        assert!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap()
                .messages()
                .is_empty()
        );
    }

    #[test]
    fn runtime_owner_checkpoint_cancellation_rolls_back_history_and_receipts() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .save_background_task(
                session.id,
                &checkpoint_shell_record(JobOwner::Child {
                    invocation_id: CHILD_INVOCATION.into(),
                }),
            )
            .unwrap();
        let previous = vec![json!(OLD_REVIEW)];
        database
            .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &previous)
            .unwrap();
        let cancelled = || !database.connection.is_autocommit();
        let retry = RuntimeRetry::new(None, &cancelled);
        let result = database.checkpoint_job_owner_runtime(
            session.id,
            CHILD_INVOCATION,
            CHILD_TASK,
            &[checkpoint_shell_message(SHELL_EVENT)],
            &retry,
        );
        assert!(matches!(
            result,
            Err(SessionError::RuntimeCancelled {
                operation: RUNTIME_OWNER_CHECKPOINT
            })
        ));
        assert_eq!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap(),
            Some(previous)
        );
        assert!(
            !database
                .background_event_accepted(session.id, SHELL_EVENT)
                .unwrap()
        );
    }

    #[test_case(false; "valid_receipt_round_trip")]
    #[test_case(true; "compaction_keeps_receipt")]
    fn owner_checkpoint_durably_accepts_real_shell_event(compact: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let record = checkpoint_shell_record(JobOwner::Child {
            invocation_id: CHILD_INVOCATION.into(),
        });
        database.save_background_task(session.id, &record).unwrap();
        let mut messages = vec![checkpoint_shell_message(SHELL_EVENT)];
        database
            .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &messages)
            .unwrap();
        if compact {
            messages = vec![json!(SHELL_OUTCOME)];
            database
                .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &messages)
                .unwrap();
        }
        drop(database);
        let database = SessionDatabase::open(&state).unwrap();
        assert!(
            database
                .background_event_accepted(session.id, SHELL_EVENT)
                .unwrap()
        );
        assert_eq!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap(),
            Some(messages)
        );
        assert!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap()
                .messages()
                .is_empty()
        );
    }

    #[test_case(false; "wrong_child_owner")]
    #[test_case(true; "invalid_event_after_valid_event")]
    fn owner_checkpoint_rejects_forged_events_atomically(invalid_event: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let owner = if invalid_event {
            CHILD_INVOCATION
        } else {
            OTHER_CHILD_INVOCATION
        };
        database
            .save_background_task(
                session.id,
                &checkpoint_shell_record(JobOwner::Child {
                    invocation_id: owner.into(),
                }),
            )
            .unwrap();
        let mut messages = vec![checkpoint_shell_message(SHELL_EVENT)];
        if invalid_event {
            messages.push(checkpoint_shell_message(INVALID_SHELL_EVENT));
        }
        assert!(
            database
                .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &messages)
                .is_err()
        );
        assert!(
            !database
                .background_event_accepted(session.id, SHELL_EVENT)
                .unwrap()
        );
        assert!(
            !database
                .background_event_accepted(session.id, INVALID_SHELL_EVENT)
                .unwrap()
        );
        assert!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap()
                .is_none()
        );
    }

    #[test_case(false; "history_write_fails")]
    #[test_case(true; "receipt_write_fails")]
    fn owner_checkpoint_storage_failure_rolls_back_history_and_receipts(receipt_failure: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .save_background_task(
                session.id,
                &checkpoint_shell_record(JobOwner::Child {
                    invocation_id: CHILD_INVOCATION.into(),
                }),
            )
            .unwrap();
        let previous = vec![json!(OLD_REVIEW)];
        database
            .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &previous)
            .unwrap();
        let table = if receipt_failure {
            "background_receipts"
        } else {
            "job_owner_checkpoints"
        };
        database.connection.execute_batch(&format!("CREATE TRIGGER fail_owner_checkpoint BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, '{CHECKPOINT_FAILURE}'); END;")).unwrap();
        let error = database
            .checkpoint_job_owner(
                session.id,
                CHILD_INVOCATION,
                CHILD_TASK,
                &[checkpoint_shell_message(SHELL_EVENT)],
            )
            .unwrap_err();
        assert!(error.to_string().contains(CHECKPOINT_FAILURE));
        assert!(
            !database
                .background_event_accepted(session.id, SHELL_EVENT)
                .unwrap()
        );
        assert_eq!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap(),
            Some(previous)
        );
    }

    #[test_case(false; "main_accepts_only_main")]
    #[test_case(true; "main_rejects_child")]
    fn main_history_validates_shell_event_owner(child: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let owner = if child {
            JobOwner::Child {
                invocation_id: CHILD_INVOCATION.into(),
            }
        } else {
            JobOwner::Main
        };
        database
            .save_background_task(session.id, &checkpoint_shell_record(owner))
            .unwrap();
        let message = serde_json::to_string(&checkpoint_shell_message(SHELL_EVENT)).unwrap();
        let transaction = database.connection.transaction().unwrap();
        let result = insert_history(
            &transaction,
            session.id,
            0,
            &PreparedHistory::new(&message).unwrap(),
        );
        if child {
            assert!(result.is_err());
            drop(transaction);
        } else {
            result.unwrap();
            transaction.commit().unwrap();
        }
        assert_eq!(
            database
                .background_event_accepted(session.id, SHELL_EVENT)
                .unwrap(),
            !child
        );
        let count: i64 = database
            .connection
            .query_row("SELECT count(*) FROM main_history_items", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, i64::from(!child));
    }

    #[test_case(false; "append_root")]
    #[test_case(true; "replace_root")]
    fn owner_checkpoint_round_trip_does_not_change_root_cursor_or_branch(replace: bool) {
        let (_temp, state) = state_dir();
        let mut root = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.set_subagent_messages(CHILD_TASK.into(), vec![TestMessage(OLD_REVIEW.into())]);
        let cursor = root.save(&session, None).unwrap();
        let before = root.stats().unwrap();
        let before_facts = root.session_facts(None).unwrap()[0].logical_bytes;
        let messages = vec![json!({"text": ARTIFACT_NAME})];
        let bytes = serde_json::to_vec(&messages).unwrap().len()
            + CHILD_INVOCATION.len()
            + CHILD_TASK.len();
        let child = SessionDatabase::open(&state).unwrap();
        child
            .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &messages)
            .unwrap();
        assert_eq!(root.stats().unwrap().logical_bytes, before.logical_bytes);
        assert_eq!(
            root.stats().unwrap().background_bytes,
            before.background_bytes + bytes as u64
        );
        assert_eq!(
            root.session_facts(None).unwrap()[0].logical_bytes,
            before_facts + bytes as u64
        );
        if replace {
            session.replace_messages(vec![TestMessage(ARTIFACT_NAME.into())]);
        } else {
            session.push_message(TestMessage(ARTIFACT_NAME.into()));
        }
        root.save(&session, Some(&cursor)).unwrap();
        let mut fork = session.clone();
        fork.id = SessionId::generate();
        fork.set_persisted_write_version(None);
        root.save(&fork, None).unwrap();
        drop(child);
        drop(root);
        let mut restored = SessionDatabase::open(&state).unwrap();
        assert_eq!(
            restored
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap(),
            Some(messages.clone())
        );
        for (id, invocation, task) in [
            (session.id, OTHER_CHILD_INVOCATION, CHILD_TASK),
            (session.id, CHILD_INVOCATION, OTHER_CHILD_TASK),
            (fork.id, CHILD_INVOCATION, CHILD_TASK),
        ] {
            assert!(
                restored
                    .load_job_owner_checkpoint::<Value>(id, invocation, task)
                    .unwrap()
                    .is_none()
            );
        }
        let loaded = restored
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        assert_eq!(loaded.messages(), session.messages());
        assert_eq!(loaded.subagent_messages(), session.subagent_messages());
        let payload = serde_json::to_string(&messages).unwrap();
        let mut visited = false;
        restored
            .visit_payload_json(session.id, |value| visited |= value == payload)
            .unwrap();
        assert!(visited);
        let lease = SessionLease::acquire(&state, session.id).unwrap();
        restored.trim(&lease).unwrap();
        assert_eq!(
            restored
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap(),
            Some(messages)
        );
        drop(lease);
        restored.delete(session.id, None).unwrap();
        assert!(
            restored
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap()
                .is_none()
        );
    }

    #[test_case(false; "invocation_task_binding")]
    #[test_case(true; "message_limit")]
    fn invalid_owner_checkpoint_preserves_previous_history(oversized: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let messages = vec![json!(ARTIFACT_NAME)];
        database
            .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &messages)
            .unwrap();
        let result = if oversized {
            database.checkpoint_job_owner(
                session.id,
                CHILD_INVOCATION,
                CHILD_TASK,
                &vec![Value::Null; MAX_OWNER_CHECKPOINT_MESSAGES + 1],
            )
        } else {
            database.checkpoint_job_owner(session.id, CHILD_INVOCATION, OTHER_CHILD_TASK, &messages)
        };
        if oversized {
            assert!(matches!(
                result,
                Err(SessionError::LimitExceeded {
                    maximum: MAX_OWNER_CHECKPOINT_MESSAGES,
                    ..
                })
            ));
        } else {
            assert!(matches!(
                result,
                Err(SessionError::JobOwnerTaskMismatch { .. })
            ));
        }
        assert_eq!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap(),
            Some(messages)
        );
    }

    #[test_case(false; "owner_count")]
    #[test_case(true; "session_bytes")]
    fn owner_checkpoint_session_limits_fail_without_replacing_history(bytes: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let messages = [Value::Null];
        if bytes {
            database
                .checkpoint_job_owner(session.id, OTHER_CHILD_INVOCATION, CHILD_TASK, &messages)
                .unwrap();
            database
                .connection
                .execute(
                    "UPDATE job_owner_checkpoints SET byte_count = ?1",
                    [MAX_OWNER_CHECKPOINT_SESSION_BYTES as i64],
                )
                .unwrap();
        } else {
            for index in 0..MAX_OWNER_CHECKPOINTS {
                database
                    .checkpoint_job_owner(
                        session.id,
                        &format!("{CHILD_INVOCATION}-{index}"),
                        CHILD_TASK,
                        &messages,
                    )
                    .unwrap();
            }
        }
        assert!(matches!(
            database.checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &messages),
            Err(SessionError::LimitExceeded { .. })
        ));
        assert!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap()
                .is_none()
        );
    }

    #[test_case("", CHILD_TASK; "empty_invocation")]
    #[test_case(CHILD_INVOCATION, ""; "empty_task")]
    fn owner_checkpoint_requires_nonempty_identity(invocation: &str, task: &str) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let error = database
            .checkpoint_job_owner(session.id, invocation, task, &[Value::Null])
            .unwrap_err();
        assert!(
            matches!(error, SessionError::CorruptDatabaseValue { reason, .. } if reason == EMPTY_OWNER_CHECKPOINT_ID)
        );
    }

    #[test_case(MAX_PAYLOAD_BYTES; "oversized_message")]
    fn owner_checkpoint_payload_limit_is_checked_before_writing(bytes: usize) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let message = "x".repeat(bytes);
        assert!(matches!(
            database.checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, &[message]),
            Err(SessionError::LimitExceeded {
                maximum: MAX_PAYLOAD_BYTES,
                ..
            })
        ));
        assert!(
            database
                .load_job_owner_checkpoint::<Value>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap()
                .is_none()
        );
    }

    #[test_case(OWNER_CHECKPOINT_PREVIOUS_SCHEMA, false; "schema_13")]
    #[test_case(OWNER_CHECKPOINT_PREVIOUS_SCHEMA, true; "session_open_schema_13")]
    fn owner_checkpoint_migration_preserves_root_history(version: i64, session_open: bool) {
        let (_temp, state) = state_dir();
        let (_fresh_temp, fresh_state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(&format!("DROP TABLE job_owner_checkpoints; DROP TABLE shell_executions; {BACKGROUND_ARCHIVE_DOWNGRADE}{SHARED_REPOSITORIES_DOWNGRADE} DROP TABLE shell_durations;"))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(database);
        let retry = SessionOpenRetry::new(session.id, &|_| unreachable!(), &|| false);
        let database = if session_open {
            SessionDatabase::open_for_session(&state, &retry).unwrap()
        } else {
            SessionDatabase::open(&state).unwrap()
        };
        let fresh = SessionDatabase::open(&fresh_state).unwrap();
        let backup = Connection::open(
            state
                .path()
                .join(BACKUPS_DIR)
                .join(format!("{SESSIONS_DB_FILE}.v{version}.bak")),
        )
        .unwrap();
        let backup_version: i64 = backup
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(backup_version, version, "{BACKUP_KEEPS_ORIGIN}");
        let backup_payload: Vec<u8> = backup
            .query_row("SELECT payload FROM main_history_items", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            decode_payload::<TestMessage>(&backup_payload, OWNER_CHECKPOINT_FIELD).unwrap(),
            session.messages()[0]
        );
        assert_eq!(
            schema_objects(&database),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        assert_eq!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap()
                .messages(),
            session.messages()
        );
        database
            .checkpoint_job_owner(session.id, CHILD_INVOCATION, CHILD_TASK, session.messages())
            .unwrap();
        assert_eq!(
            database
                .load_job_owner_checkpoint::<TestMessage>(session.id, CHILD_INVOCATION, CHILD_TASK)
                .unwrap()
                .unwrap(),
            session.messages()
        );
    }

    fn permission_repair_fixture(
        database: &mut SessionDatabase,
    ) -> (RawPermissionSnapshot, RawPermissionSnapshot) {
        let record = |lifetime: &str| {
            json!({
                "id": RuleId::generate().to_string(), "created_at": 1,
                "review": {"input_summary": OLD_REVIEW}, "unknown_record_field": [1, 2],
                "rule": {"subject": {"kind": "native", "owner": "workcell", "contract": "file.read.v1"},
                    "executor": "native", "resources": [], "arguments": {"constraint": "unconstrained"},
                    "lifetime": lifetime, "effect": "deny"}
            })
        };
        database
            .global_state_set(PERMISSION_RULES_KEY, &json!([record("global")]))
            .unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(OLD_REVIEW.into()));
        database.save(&session, None).unwrap();
        let metadata: String = database
            .connection
            .query_row("SELECT metadata FROM sessions", [], |row| row.get(0))
            .unwrap();
        let mut metadata: Value = serde_json::from_str(&metadata).unwrap();
        metadata[PERMISSION_METADATA_KEY] = json!([record("conversation")]);
        metadata["unknown_session_field"] = json!({"preserve": OLD_REVIEW});
        let metadata = serde_json::to_string(&metadata).unwrap();
        database.connection.execute("UPDATE sessions SET logical_bytes = logical_bytes + length(CAST(?1 AS BLOB)) - length(CAST(metadata AS BLOB)), metadata = ?1", [&metadata]).unwrap();
        let before = database.raw_permission_snapshot().unwrap();
        let mut after = before.clone();
        let review = json!({"tool": "file_read", "authority": "Bound tool; input unconstrained; resources unconstrained", "resources": [], "source": "unavailable"});
        let mut persistent: Value =
            serde_json::from_str(after.persistent.as_ref().unwrap()).unwrap();
        persistent[0]["review"] = review.clone();
        after.persistent = Some(serde_json::to_string(&persistent).unwrap());
        let mut metadata: Value = serde_json::from_str(&after.sessions[0].metadata).unwrap();
        metadata[PERMISSION_METADATA_KEY][0]["review"] = review;
        after.sessions[0].metadata = serde_json::to_string(&metadata).unwrap();
        (before, after)
    }

    #[test_case(false; "backup_and_accounting")]
    #[test_case(true; "rollback_after_persistent_update")]
    fn permission_review_repair_is_atomic_and_backed_up(fail: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let (before, after) = permission_repair_fixture(&mut database);
        let stats = database.stats().unwrap();
        let protected = |connection: &Connection| -> (String, Vec<u8>, i64, i64) {
            connection.query_row("SELECT token_usage, (SELECT payload FROM main_history_items LIMIT 1), updated_at, history_item_count FROM sessions", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).unwrap()
        };
        let original = protected(&database.connection);
        if fail {
            database.connection.execute_batch(&format!("CREATE TRIGGER fail_permission_repair BEFORE UPDATE OF metadata ON sessions BEGIN SELECT RAISE(ABORT, '{REPAIR_FAILURE}'); END;")).unwrap();
        }
        drop(database);
        let result = SessionDatabase::repair_permission_reviews(&state, &before, &after);
        let database = SessionDatabase::open_read_only(&state).unwrap();
        assert_eq!(protected(&database.connection), original);
        if fail {
            assert!(result.unwrap_err().to_string().contains(REPAIR_FAILURE));
            assert_eq!(database.raw_permission_snapshot().unwrap(), before);
            assert_eq!(database.stats().unwrap().logical_bytes, stats.logical_bytes);
        } else {
            let backup_path = result.unwrap();
            assert_eq!(
                backup_path.parent(),
                Some(state.path().join(BACKUPS_DIR).as_path())
            );
            let backup = Connection::open(backup_path).unwrap();
            assert_eq!(raw_permission_snapshot_on(&backup).unwrap(), before);
            assert_eq!(protected(&backup), original);
            let current = database.raw_permission_snapshot().unwrap();
            assert_eq!(current.persistent, after.persistent);
            assert_eq!(current.sessions[0].metadata, after.sessions[0].metadata);
            assert_eq!(
                current.sessions[0].write_version,
                before.sessions[0].write_version + 1
            );
            let delta =
                after.sessions[0].metadata.len() as i64 - before.sessions[0].metadata.len() as i64;
            assert_eq!(
                database.stats().unwrap().logical_bytes as i64,
                stats.logical_bytes as i64 + delta
            );
        }
    }

    #[test_case("state"; "stale_inventory")]
    #[test_case("session"; "stale_session")]
    #[test_case("authority"; "authority_change")]
    #[test_case("unknown"; "unknown_metadata_change")]
    #[test_case("locked"; "active_reader")]
    #[test_case("invalid"; "invalid_old_record")]
    fn permission_review_repair_refuses_unsafe_apply(case: &str) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let (mut before, mut after) = permission_repair_fixture(&mut database);
        match case {
            "state" => database
                .global_state_set(PERMISSION_RULES_KEY, &json!([]))
                .unwrap(),
            "session" => {
                database
                    .connection
                    .execute("UPDATE sessions SET write_version = write_version + 1", [])
                    .unwrap();
            }
            "authority" => {
                let mut value: Value =
                    serde_json::from_str(after.persistent.as_ref().unwrap()).unwrap();
                value[0]["rule"]["effect"] = json!("allow");
                after.persistent = Some(value.to_string());
            }
            "unknown" => {
                let mut value: Value = serde_json::from_str(&after.sessions[0].metadata).unwrap();
                value["unknown_session_field"] = json!(false);
                after.sessions[0].metadata = value.to_string();
            }
            "invalid" => {
                let mut value: Value =
                    serde_json::from_str(before.persistent.as_ref().unwrap()).unwrap();
                value[0]["id"] = json!(OLD_REVIEW);
                before.persistent = Some(value.to_string());
            }
            _ => {}
        }
        let unchanged = database.raw_permission_snapshot().unwrap();
        if case == "locked" {
            assert!(SessionDatabase::repair_permission_reviews(&state, &before, &after).is_err());
            assert_eq!(database.raw_permission_snapshot().unwrap(), unchanged);
        } else {
            drop(database);
            assert!(SessionDatabase::repair_permission_reviews(&state, &before, &after).is_err());
            let database = SessionDatabase::open_read_only(&state).unwrap();
            assert_eq!(database.raw_permission_snapshot().unwrap(), unchanged);
        }
    }

    #[test_case(0, usize::MAX, usize::MAX; "row_limit")]
    #[test_case(usize::MAX, 0, usize::MAX; "byte_limit")]
    #[test_case(usize::MAX, usize::MAX, 0; "oversized_row")]
    fn permission_history_scan_reports_bounds(rows: usize, bytes: usize, row_bytes: usize) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        permission_repair_fixture(&mut database);
        let report = database
            .visit_permission_history(
                rows.min(i64::MAX as usize),
                bytes,
                row_bytes.min(i64::MAX as usize),
                |_, _| panic!("out-of-budget payload visited"),
            )
            .unwrap();
        assert!(report.truncated || report.oversized_rows > 0);
    }

    #[test_case("valid", true; "prefixed_uuidv7")]
    #[test_case("legacy", true; "legacy_base58_uuidv7")]
    #[test_case("version", false; "wrong_uuid_version")]
    #[test_case("variant", false; "wrong_uuid_variant")]
    #[test_case("zero_time", false; "zero_creation_timestamp")]
    #[test_case("oversized", false; "bounded_id_parser")]
    fn history_record_identity_requires_uuidv7(case: &str, valid: bool) {
        let mut bytes = HISTORY_UUID.to_be_bytes();
        match case {
            "version" => bytes[UUID_VERSION_BYTE] = 0,
            "variant" => bytes[UUID_VARIANT_BYTE] = 0,
            "zero_time" => bytes[..UUID_VERSION_BYTE].fill(0),
            _ => {}
        }
        let id = ItemId::from_bytes(bytes);
        let text = match case {
            "oversized" => "x".repeat(MAX_HISTORY_ID_BYTES + 1),
            "legacy" => id.legacy_base58(),
            _ => id.to_string(),
        };
        let identity = history_record_identity(&json!({"id": text}));
        assert_eq!(identity.is_some(), valid);
        if valid {
            assert_eq!(identity, Some((id, HISTORY_TIME_MS)));
        }
    }

    #[test_case("migration"; "does_not_wait_for_exclusive_migration_lock")]
    fn history_read_only_open_is_nonblocking(_case: &str) {
        let (_temp, state) = state_dir();
        drop(SessionDatabase::open(&state).unwrap());
        let lock = existing_state_lock(&state.path().join(SESSIONS_DB_LOCK_FILE)).unwrap();
        lock.lock().unwrap();
        let result = SessionDatabase::open_read_only_nonblocking(&state);
        assert!(
            matches!(result, Err(SessionError::Storage(StorageError::Io(error))) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }

    #[test_case(true; "opens_while_another_connection_holds_it")]
    #[test_case(false; "refuses_one_closed_without_its_wal")]
    fn a_shared_read_only_open_needs_the_database_held_open(held: bool) {
        let (_temp, state) = state_dir();
        let writer = SessionDatabase::open(&state).unwrap();
        let _writer = if held {
            Some(writer)
        } else {
            configure_wal_retention(&writer.connection, false).unwrap();
            drop(writer);
            None
        };

        let result = SessionDatabase::open_read_only_shared(&state, Duration::ZERO);

        match result {
            Ok(_) => assert!(held),
            Err(SessionError::Storage(StorageError::Io(error))) => {
                assert!(!held);
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            }
            Err(error) => panic!("{error}"),
        }
    }

    #[test_case(false; "source_records_have_validated_id_and_timestamp")]
    #[test_case(true; "partial_read_failure_retains_scan_counts")]
    fn history_record_visitor_preserves_source_and_partial_reports(corrupt: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        database.save(&session, None).unwrap();
        let id = ItemId::from_bytes(HISTORY_UUID.to_be_bytes());
        let payload = json!({"id": id, "type": "tool_call"}).to_string();
        database
            .connection
            .execute(
                "UPDATE main_history_items SET payload = ?1, byte_count = ?2",
                params![compress_payload(&payload).unwrap(), payload.len() as i64],
            )
            .unwrap();
        if corrupt {
            database
                .connection
                .execute(
                    "UPDATE main_history_items SET ordinal = -1 WHERE ordinal = 0",
                    [],
                )
                .unwrap();
        }
        let read_only = SessionDatabase::open_read_only_nonblocking(&state).unwrap();
        let limits = HistoryReadLimits {
            max_sessions: 2,
            max_rows: 4,
            max_bytes: MAX_PAYLOAD_BYTES,
            max_row_bytes: MAX_PAYLOAD_BYTES,
        };
        let mut report = HistoryReadReport::default();
        let mut visited = 0;
        let result = read_only.visit_history_records(
            CWD,
            &limits,
            &mut report,
            || false,
            |record| {
                assert_eq!(record.session_id, session.id);
                assert_eq!(record.history_id, id);
                assert_eq!(record.timestamp_ms, HISTORY_TIME_MS);
                assert_eq!(record.current_cwd, CWD);
                assert_eq!(record.subagent_id, None);
                visited += 1;
                ControlFlow::Continue(())
            },
        );
        assert_eq!(result.is_err(), corrupt);
        assert_eq!(report.rows, 2);
        assert_eq!(report.bytes, payload.len() * 2);
        assert_eq!(visited, if corrupt { 1 } else { 2 });
    }

    fn history_session(
        database: &mut SessionDatabase,
        serial: u64,
        main_rows: usize,
        subagent_rows: usize,
    ) -> SessionId {
        let mut session = TestSession::new(MODEL, CWD);
        session.id = SessionId::from_bytes((HISTORY_UUID + u128::from(serial)).to_be_bytes());
        session.replace_messages(vec![TestMessage(ARTIFACT_NAME.into()); main_rows]);
        if subagent_rows > 0 {
            session.set_subagent_messages(
                HISTORY_STREAM.into(),
                vec![TestMessage(ARTIFACT_NAME.into()); subagent_rows],
            );
        }
        session.updated_at = serial;
        database.save(&session, None).unwrap();
        let payload = json!({"id": session.id.cast::<Item>(), "type": "tool_call"}).to_string();
        for table in ["main_history_items", "subagent_history_items"] {
            database
                .connection
                .execute(
                    &format!(
                        "UPDATE {table} SET payload = ?1, byte_count = ?2 WHERE session_id = ?3"
                    ),
                    params![
                        compress_payload(&payload).unwrap(),
                        payload.len() as i64,
                        session.id.as_bytes().as_slice()
                    ],
                )
                .unwrap();
        }
        session.id
    }

    #[test_case(None; "generic_history_keeps_existing_session_order")]
    #[test_case(Some(HISTORY_SESSION_CAP); "fair_history_reaches_older_parent")]
    fn session_row_limit_is_opt_in(cap: Option<usize>) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let older = history_session(&mut database, 1, 2, 0);
        let newer = history_session(&mut database, 2, HISTORY_LARGE_SESSION_ROWS, 0);
        let limits = HistoryReadLimits {
            max_sessions: 2,
            max_rows: HISTORY_SESSION_CAP + 2,
            max_bytes: MAX_PAYLOAD_BYTES,
            max_row_bytes: MAX_PAYLOAD_BYTES,
        };
        let read_only = SessionDatabase::open_read_only_nonblocking(&state).unwrap();
        let mut report = HistoryReadReport::default();
        let mut visited = Vec::new();
        let visit = |row: HistoryRecord<'_>| {
            visited.push(row.session_id);
            ControlFlow::Continue(())
        };
        if cap.is_some() {
            read_only
                .visit_history_records_with_session_limit(
                    CWD,
                    &limits,
                    cap,
                    &mut report,
                    || false,
                    visit,
                )
                .unwrap();
        } else {
            read_only
                .visit_history_records(CWD, &limits, &mut report, || false, visit)
                .unwrap();
        }
        assert_eq!(report.max_rows_per_session, cap);
        assert_eq!(report.rows, limits.max_rows);
        assert_eq!(report.sessions, if cap.is_some() { 2 } else { 1 });
        assert_eq!(report.session_row_cutoffs, usize::from(cap.is_some()));
        assert!(report.truncated);
        assert!(!report.stopped);
        let newest_rows = cap.unwrap_or(limits.max_rows);
        assert_eq!(&visited[..newest_rows], vec![newer; newest_rows]);
        if cap.is_some() {
            assert_eq!(&visited[newest_rows..], [older, older]);
        }
        assert_eq!(report.per_session[0].session_id, newer);
        assert_eq!(report.per_session[0].rows, newest_rows);
        assert_eq!(report.per_session[0].row_cutoff, cap.is_some());
        assert_eq!(
            report.per_session.iter().map(|row| row.rows).sum::<usize>(),
            report.rows
        );
        assert_eq!(
            report
                .per_session
                .iter()
                .map(|row| row.bytes)
                .sum::<usize>(),
            report.bytes
        );
        assert_eq!(read_only.connection.total_changes(), 0);
    }

    #[test_case(0, 0, false; "empty_session_is_complete")]
    #[test_case(HISTORY_SESSION_CAP, 0, false; "exact_main_limit_is_complete")]
    #[test_case(2, 2, false; "exact_combined_limit_is_complete")]
    #[test_case(0, HISTORY_SESSION_CAP, false; "exact_subagent_limit_is_complete")]
    #[test_case(HISTORY_SESSION_CAP, 1, true; "subagent_probe_proves_cutoff")]
    #[test_case(1, HISTORY_SESSION_CAP, true; "main_and_subagents_share_one_cap")]
    #[test_case(0, HISTORY_SESSION_CAP + 1, true; "subagents_are_bounded")]
    fn session_cutoff_requires_an_unread_row(main: usize, subagent: usize, cutoff: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        history_session(&mut database, 1, 1, 0);
        let newest = history_session(&mut database, 2, main, subagent);
        let limits = HistoryReadLimits {
            max_sessions: 2,
            max_rows: HISTORY_LARGE_SESSION_ROWS,
            max_bytes: MAX_PAYLOAD_BYTES,
            max_row_bytes: MAX_PAYLOAD_BYTES,
        };
        let mut report = HistoryReadReport::default();
        database
            .visit_history_records_with_session_limit(
                CWD,
                &limits,
                Some(HISTORY_SESSION_CAP),
                &mut report,
                || false,
                |_| ControlFlow::Continue(()),
            )
            .unwrap();
        assert_eq!(report.sessions, 2);
        assert_eq!(report.per_session[0].session_id, newest);
        assert_eq!(
            report.per_session[0].rows,
            HISTORY_SESSION_CAP.min(main + subagent)
        );
        assert_eq!(report.per_session[0].row_cutoff, cutoff);
        assert_eq!(report.per_session[1].rows, 1);
        assert_eq!(report.truncated, cutoff);
        assert_eq!(report.session_row_cutoffs, usize::from(cutoff));
    }

    #[test_case("invalid"; "invalid_rows_consume_session_budget")]
    #[test_case("oversized"; "oversized_rows_consume_session_budget")]
    #[test_case("duplicate"; "duplicate_rows_consume_session_budget")]
    fn skipped_rows_cannot_starve_other_sessions(kind: &str) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let older = history_session(&mut database, 1, 1, 0);
        let newest = history_session(&mut database, 2, HISTORY_LARGE_SESSION_ROWS, 0);
        let mut limits = HistoryReadLimits {
            max_sessions: 2,
            max_rows: HISTORY_LARGE_SESSION_ROWS,
            max_bytes: MAX_PAYLOAD_BYTES,
            max_row_bytes: MAX_PAYLOAD_BYTES,
        };
        let payload = match kind {
            "invalid" => Some(json!({"type": "tool_call"}).to_string()),
            "oversized" => {
                limits.max_row_bytes = MAX_IDENTIFIER_BYTES;
                Some(
                    json!({
                        "id": newest.cast::<Item>(),
                        "type": "tool_call",
                        "content": "x".repeat(MAX_IDENTIFIER_BYTES + 1),
                    })
                    .to_string(),
                )
            }
            _ => None,
        };
        if let Some(payload) = payload {
            database.connection.execute(
                "UPDATE main_history_items SET payload = ?1, byte_count = ?2 WHERE session_id = ?3",
                params![
                    compress_payload(&payload).unwrap(),
                    payload.len() as i64,
                    newest.as_bytes().as_slice()
                ],
            ).unwrap();
        }
        let mut report = HistoryReadReport::default();
        let mut visited = Vec::new();
        database
            .visit_history_records_with_session_limit(
                CWD,
                &limits,
                Some(HISTORY_SESSION_CAP),
                &mut report,
                || false,
                |row| {
                    visited.push(row.session_id);
                    ControlFlow::Continue(())
                },
            )
            .unwrap();
        assert_eq!(report.rows, HISTORY_SESSION_CAP + 1);
        assert_eq!(report.session_row_cutoffs, 1);
        assert_eq!(
            report.invalid_records,
            if kind == "invalid" {
                HISTORY_SESSION_CAP
            } else {
                0
            }
        );
        assert_eq!(
            report.oversized_rows,
            if kind == "oversized" {
                HISTORY_SESSION_CAP
            } else {
                0
            }
        );
        assert_eq!(visited.last(), Some(&older));
        assert_eq!(
            visited.len(),
            if kind == "duplicate" {
                HISTORY_SESSION_CAP + 1
            } else {
                1
            }
        );
    }

    #[test_case(false; "stop_hook_at_session_boundary")]
    #[test_case(true; "visitor_stop_at_session_boundary")]
    fn fair_history_honors_stop_before_probing_or_advancing(visitor_stop: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        history_session(&mut database, 1, 1, 0);
        history_session(&mut database, 2, HISTORY_LARGE_SESSION_ROWS, 0);
        let limits = HistoryReadLimits {
            max_sessions: 2,
            max_rows: HISTORY_LARGE_SESSION_ROWS,
            max_bytes: MAX_PAYLOAD_BYTES,
            max_row_bytes: MAX_PAYLOAD_BYTES,
        };
        let visited = Cell::new(0);
        let mut report = HistoryReadReport::default();
        database
            .visit_history_records_with_session_limit(
                CWD,
                &limits,
                Some(HISTORY_SESSION_CAP),
                &mut report,
                || !visitor_stop && visited.get() == HISTORY_SESSION_CAP,
                |_| {
                    visited.set(visited.get() + 1);
                    if visitor_stop && visited.get() == HISTORY_SESSION_CAP {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                },
            )
            .unwrap();
        assert!(report.stopped);
        assert!(!report.truncated);
        assert_eq!(report.rows, HISTORY_SESSION_CAP);
        assert_eq!(report.sessions, 1);
        assert_eq!(report.session_row_cutoffs, 0);
    }

    #[test_case(HISTORY_SESSION_CAP; "one_snapshot_across_parent_sessions")]
    fn fair_history_keeps_the_read_only_snapshot(cap: usize) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let older = history_session(&mut database, 1, 1, 0);
        let newest = history_session(&mut database, 2, 1, 0);
        let read_only = SessionDatabase::open_read_only_nonblocking(&state).unwrap();
        let limits = HistoryReadLimits {
            max_sessions: 2,
            max_rows: HISTORY_LARGE_SESSION_ROWS,
            max_bytes: MAX_PAYLOAD_BYTES,
            max_row_bytes: MAX_PAYLOAD_BYTES,
        };
        let mut report = HistoryReadReport::default();
        read_only.visit_history_records_with_session_limit(
            CWD, &limits, Some(cap), &mut report, || false,
            |row| {
                if row.session_id == newest {
                    let payload = json!({"id": older.cast::<Item>(), "type": "tool_call"}).to_string();
                    database.connection.execute(
                        "INSERT INTO main_history_items (session_id, ordinal, payload, byte_count) VALUES (?1, 1, ?2, ?3)",
                        params![
                            older.as_bytes().as_slice(),
                            compress_payload(&payload).unwrap(),
                            payload.len() as i64
                        ],
                    ).unwrap();
                }
                ControlFlow::Continue(())
            },
        ).unwrap();
        assert_eq!(report.rows, 2);
        assert!(!report.truncated);
        assert_eq!(read_only.connection.total_changes(), 0);
        let mut after = HistoryReadReport::default();
        read_only
            .visit_history_records_with_session_limit(
                CWD,
                &limits,
                Some(cap),
                &mut after,
                || false,
                |_| ControlFlow::Continue(()),
            )
            .unwrap();
        assert_eq!(after.rows, report.rows + 1);
    }

    const STREAM: &str = "stream";
    const OTHER_STREAM: &str = "other-stream";
    const SPEC_MODEL: &str = "spec-model";
    const CHANGED_SPEC_MODEL: &str = "changed-spec-model";
    const STREAM_WRITES: &str = "streams";
    const AUXILIARY_WRITES: &str = "auxiliary";
    const COUNT_ROW_WRITES: &str = "
        CREATE TEMP TABLE row_writes(target TEXT NOT NULL);
        CREATE TEMP TRIGGER stream_insert AFTER INSERT ON main.subagent_streams
            BEGIN INSERT INTO row_writes VALUES ('streams'); END;
        CREATE TEMP TRIGGER stream_update AFTER UPDATE ON main.subagent_streams
            BEGIN INSERT INTO row_writes VALUES ('streams'); END;
        CREATE TEMP TRIGGER subagent_insert AFTER INSERT ON main.subagents
            BEGIN INSERT INTO row_writes VALUES ('auxiliary'); END;
        CREATE TEMP TRIGGER tool_usage_insert AFTER INSERT ON main.session_tool_usage
            BEGIN INSERT INTO row_writes VALUES ('auxiliary'); END;
    ";

    fn task_spec(model: &str) -> StoredSubagentTaskSpec {
        serde_json::from_value(json!({ "model": model })).unwrap()
    }

    fn row_writes(database: &SessionDatabase, target: &str) -> i64 {
        database
            .connection
            .query_row(
                "SELECT count(*) FROM row_writes WHERE target = ?1",
                params![target],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn append(session: &mut TestSession) {
        session.push_message(TestMessage("appended".into()));
    }

    fn change_spec(session: &mut TestSession) {
        session.set_subagent_history(
            STREAM.into(),
            vec![TestMessage("child".into())],
            Some(task_spec(CHANGED_SPEC_MODEL)),
        );
    }

    fn add_stream(session: &mut TestSession) {
        session.set_subagent_messages(OTHER_STREAM.into(), Vec::new());
    }

    fn use_tool(session: &mut TestSession) {
        session.add_tool_usage(TOOL_NAME, TOOL_SOURCE, ToolOutcome::Ok, 1, 1);
    }

    #[test_case(append, false, false, false ; "an_append_after_save")]
    #[test_case(append, true, false, false ; "an_append_after_load")]
    #[test_case(change_spec, false, true, false ; "a_changed_spec_after_save")]
    #[test_case(change_spec, true, true, false ; "a_changed_spec_after_load")]
    #[test_case(add_stream, false, true, false ; "a_new_stream")]
    #[test_case(use_tool, false, false, true ; "a_tool_usage_change_after_save")]
    #[test_case(use_tool, true, false, true ; "a_tool_usage_change_after_load")]
    fn a_delta_save_rewrites_only_changed_stream_and_auxiliary_rows(
        mutate: fn(&mut TestSession),
        reload: bool,
        streams_written: bool,
        auxiliary_written: bool,
    ) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("first".into()));
        session.set_subagent_history(
            STREAM.into(),
            vec![TestMessage("child".into())],
            Some(task_spec(SPEC_MODEL)),
        );
        session.set_subagents(vec![stored_subagent(STREAM, StoredSubagentOutcome::Done)]);
        session.add_tool_usage(TOOL_NAME, TOOL_SOURCE, ToolOutcome::Cancelled, 1, 1);
        let mut cursor = database.save(&session, None).unwrap();
        if reload {
            (session, cursor) = database.load_with_cursor(session.id).unwrap();
        }
        database.connection.execute_batch(COUNT_ROW_WRITES).unwrap();
        mutate(&mut session);
        let base_write_version = cursor.write_version();
        database.save(&session, Some(&cursor)).unwrap();
        assert_eq!(
            (
                row_writes(&database, STREAM_WRITES) > 0,
                row_writes(&database, AUXILIARY_WRITES) > 0,
            ),
            (streams_written, auxiliary_written)
        );
        assert_eq!(
            database.write_version(session.id).unwrap(),
            Some(base_write_version + 1)
        );
        let loaded: TestSession = database.load(session.id).unwrap();
        assert_eq!(loaded.messages(), session.messages());
        assert_eq!(loaded.subagent_messages(), session.subagent_messages());
        assert_eq!(loaded.subagent_task_specs(), session.subagent_task_specs());
        assert_eq!(loaded.subagents(), session.subagents());
        assert_eq!(loaded.tool_usage(), session.tool_usage());
    }

    const CALL_A: &str = "call-a";
    const CALL_B: &str = "call-b";
    const ORPHAN_OUTPUT: &str = "orphan";
    const ORPHAN_STREAM: &str = "orphan-stream";
    const SWITCHED_MODEL: &str = "switched-model";
    const SWITCHED_CWD: &str = "/switched";
    const COUNT_HISTORY_DELETES: &str = "
        CREATE TEMP TABLE history_deletes(n INTEGER NOT NULL);
        CREATE TEMP TRIGGER history_delete AFTER DELETE ON main.main_history_items
            BEGIN INSERT INTO history_deletes VALUES (1); END;
    ";

    fn messages(texts: &[&str]) -> Vec<TestMessage> {
        texts
            .iter()
            .map(|text| TestMessage((*text).into()))
            .collect()
    }

    fn rewritable_session(database: &mut SessionDatabase) -> (TestSession, SessionCursor) {
        let mut session = TestSession::new(MODEL, CWD);
        for message in messages(&[CALL_A, CALL_B]) {
            session.push_message(message);
        }
        for id in [CALL_A, CALL_B, ORPHAN_OUTPUT] {
            session.insert_tool_output(id.into(), json!({ "output": id }));
        }
        session.set_subagent_history(
            CALL_B.into(),
            messages(&["child-1", "child-2"]),
            Some(task_spec(SPEC_MODEL)),
        );
        session.set_subagent_messages(ORPHAN_STREAM.into(), messages(&["orphan-child"]));
        session.set_subagents(vec![stored_subagent(CALL_B, StoredSubagentOutcome::Done)]);
        let cursor = database.save(&session, None).unwrap();
        (session, cursor)
    }

    fn prune(session: &mut TestSession) {
        session.prune_orphans(|message| vec![message.0.clone()]);
    }

    fn compact(session: &mut TestSession) {
        session.replace_messages(messages(&[CALL_B]));
    }

    fn replace_output(session: &mut TestSession) {
        session.insert_tool_output(CALL_A.into(), json!("replaced"));
    }

    fn rewrite_stream(session: &mut TestSession) {
        session.set_subagent_messages(CALL_B.into(), messages(&["child-1-edited"]));
    }

    fn readd_after_prune(session: &mut TestSession) {
        prune(session);
        session.insert_tool_output(ORPHAN_OUTPUT.into(), json!("again"));
        session.set_subagent_messages(ORPHAN_STREAM.into(), messages(&["readded"]));
    }

    fn switch_model(session: &mut TestSession) {
        session.set_model(SWITCHED_MODEL.into());
    }

    fn switch_cwd(session: &mut TestSession) {
        session.set_cwd(SWITCHED_CWD.into());
    }

    fn stored_rows(database: &SessionDatabase, id: SessionId) -> Vec<String> {
        let mut rows = Vec::new();
        for sql in [
            "SELECT CAST(ordinal AS TEXT), payload, byte_count FROM main_history_items \
             WHERE session_id = ?1 ORDER BY ordinal",
            "SELECT tool_id, payload, byte_count FROM tool_outputs \
             WHERE session_id = ?1 ORDER BY tool_id",
            "SELECT subagent_id || '/' || ordinal, payload, byte_count FROM subagent_history_items \
             WHERE session_id = ?1 ORDER BY subagent_id, ordinal",
        ] {
            let mut statement = database.connection.prepare(sql).unwrap();
            let mut query = statement.query(params![id.as_bytes().as_slice()]).unwrap();
            while let Some(row) = query.next().unwrap() {
                let key: String = row.get(0).unwrap();
                let payload = decompress_payload(&row.get::<_, Vec<u8>>(1).unwrap(), "payload");
                let bytes: i64 = row.get(2).unwrap();
                rows.push(format!("{key}={}:{bytes}", payload.unwrap()));
            }
        }
        for sql in [
            "SELECT subagent_id || '=' || coalesce(task_spec, '') FROM subagent_streams \
             WHERE session_id = ?1 ORDER BY subagent_id",
            "SELECT tool_use_id FROM subagents WHERE session_id = ?1 ORDER BY ordinal",
            "SELECT cwd || ':' || model || ':' || logical_bytes || ':' || history_item_count \
             || ':' || tool_output_count || ':' || subagent_item_count FROM sessions WHERE id = ?1",
        ] {
            let mut statement = database.connection.prepare(sql).unwrap();
            let mut query = statement.query(params![id.as_bytes().as_slice()]).unwrap();
            while let Some(row) = query.next().unwrap() {
                rows.push(row.get(0).unwrap());
            }
        }
        rows
    }

    #[test_case(compact, true ; "a_compaction")]
    #[test_case(replace_output, false ; "a_replaced_tool_output")]
    #[test_case(rewrite_stream, false ; "a_rewritten_subagent_stream")]
    #[test_case(prune, false ; "removed_outputs_and_streams")]
    #[test_case(readd_after_prune, false ; "outputs_and_streams_readded_after_removal")]
    #[test_case(switch_model, false ; "a_model_switch")]
    #[test_case(switch_cwd, false ; "a_cwd_switch")]
    fn a_targeted_save_stores_what_a_full_save_would(
        mutate: fn(&mut TestSession),
        history_rewritten: bool,
    ) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let (mut session, cursor) = rewritable_session(&mut database);
        database
            .connection
            .execute_batch(COUNT_HISTORY_DELETES)
            .unwrap();
        mutate(&mut session);

        database.save(&session, Some(&cursor)).unwrap();

        let history_deletes: i64 = database
            .connection
            .query_row("SELECT count(*) FROM history_deletes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(history_deletes > 0, history_rewritten);
        let targeted = stored_rows(&database, session.id);
        let loaded: TestSession = database.load(session.id).unwrap();
        assert_eq!(loaded.messages(), session.messages());
        assert_eq!(loaded.tool_outputs, session.tool_outputs);
        assert_eq!(loaded.subagent_messages(), session.subagent_messages());
        assert_eq!(loaded.subagent_task_specs(), session.subagent_task_specs());
        assert_eq!(
            (loaded.model, loaded.cwd),
            (session.model.clone(), session.cwd.clone())
        );
        database.save(&session, None).unwrap();
        assert_eq!(targeted, stored_rows(&database, session.id));
    }

    #[test]
    fn a_targeted_compaction_archives_the_longer_history() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let (mut session, cursor) = rewritable_session(&mut database);
        compact(&mut session);

        database.save(&session, Some(&cursor)).unwrap();

        let archive_dir = state
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        assert_eq!(fs::read_dir(archive_dir).unwrap().count(), 1);
        let pending: i64 = database
            .connection
            .query_row("SELECT count(*) FROM pending_archives", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(pending, 0);
    }

    #[test_case(replace_output ; "a_replaced_tool_output")]
    #[test_case(prune ; "removed_outputs_and_streams")]
    fn a_targeted_save_still_detects_a_concurrent_writer(mutate: fn(&mut TestSession)) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let (mut session, cursor) = rewritable_session(&mut database);
        mutate(&mut session);
        database
            .connection
            .execute(
                "UPDATE sessions SET write_version = write_version + 1 WHERE id = ?1",
                params![session.id.as_bytes().as_slice()],
            )
            .unwrap();
        let before = stored_rows(&database, session.id);

        let error = database.save(&session, Some(&cursor)).unwrap_err();

        assert!(matches!(
            error,
            SessionError::ConcurrentSessionWriter { .. }
        ));
        assert_eq!(stored_rows(&database, session.id), before);
    }

    fn stored_subagent(id: &str, outcome: StoredSubagentOutcome) -> StoredSubagent {
        StoredSubagent {
            tool_use_id: id.into(),
            parent_tool_use_id: Some(id.into()),
            root_tool_use_id: Some(id.into()),
            name: format!("task {id}"),
            model: Some(MODEL.into()),
            thinking: Some(SUBAGENT_THINKING.into()),
            fast: true,
            outcome,
        }
    }

    fn relocation_request(database: &SessionDatabase, cwd: &str, bulk: bool) -> SessionRelocation {
        SessionRelocation {
            sessions: database
                .local_session_locations()
                .unwrap()
                .into_iter()
                .filter(|session| session.cwd == cwd)
                .collect(),
            source_cwd: bulk.then(|| cwd.to_owned()),
            destination: RELOCATION_DESTINATION.into(),
            include_project_usage: bulk,
            keep_plan: false,
        }
    }

    fn ledger_entry(cwd: &str) -> LedgerEntry<'_> {
        LedgerEntry {
            bucket_start: 0,
            provider: LEDGER_PROVIDER,
            provider_account: "",
            model: MODEL,
            cwd,
            purpose: LedgerPurpose::Chat,
            ephemeral: false,
            subscription: false,
            usage: StoredTokenUsage {
                input: 2,
                output: 3,
                cache_creation: 5,
                cache_read: 7,
                ..StoredTokenUsage::default()
            },
            cost: Some(LEDGER_COST),
        }
    }

    fn seed_colliding_usage(database: &SessionDatabase) -> Vec<UsageBucket> {
        for cwd in [CWD, RELOCATION_DESTINATION, RELOCATION_NESTED] {
            database.record_usage(&ledger_entry(cwd)).unwrap();
        }
        database.usage_buckets(None).unwrap()
    }

    /// A percentile reports the top of the bucket the call landed in, so the
    /// expected value is the ceiling of a duration rather than the duration.
    const P95_OF_30_MS: u64 = 31;
    const P95_OF_40_MS: u64 = 43;
    const P95_OF_60_MS: u64 = 63;
    const P95_OF_90_MS: u64 = 95;

    fn record_tool_at(
        database: &SessionDatabase,
        bucket_start: i64,
        cwd: &str,
        outcome: ToolOutcome,
        duration_ms: u64,
    ) {
        database
            .record_tool_call(&ToolLedgerEntry {
                bucket_start,
                tool: TOOL_NAME,
                source: TOOL_SOURCE,
                cwd,
                outcome,
                calls: 1,
                duration_ms,
                tokens: u64::from(TOOL_TOKENS),
                latency: &Latency::of(duration_ms),
            })
            .unwrap();
    }

    fn record_tool(database: &SessionDatabase, cwd: &str, outcome: ToolOutcome, duration_ms: u64) {
        record_tool_at(database, 0, cwd, outcome, duration_ms);
    }

    #[test]
    fn recorded_tool_calls_accumulate_and_keep_the_distribution() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        record_tool(&database, CWD, ToolOutcome::Ok, 90);
        record_tool(&database, CWD, ToolOutcome::Ok, 10);
        record_tool(&database, CWD, ToolOutcome::Timeout, 5);

        let buckets = database.tool_buckets(None, None).unwrap();
        assert_eq!(buckets.len(), 2, "{OUTCOME_SPLITS_ROWS}");
        let ok = buckets
            .iter()
            .find(|bucket| bucket.outcome == ToolOutcome::Ok)
            .unwrap();
        assert_eq!(ok.calls, 2);
        assert_eq!(ok.duration_ms, 100);
        assert_eq!(ok.tokens, u64::from(TOOL_TOKENS) * 2);
        assert_eq!(ok.latency.percentile(1.0), Some(P95_OF_90_MS));
    }

    #[test]
    fn tool_buckets_filter_to_one_project() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        for cwd in [CWD, RELOCATION_DESTINATION] {
            record_tool(&database, cwd, ToolOutcome::Ok, 1);
        }

        assert_eq!(database.tool_buckets(None, Some(CWD)).unwrap().len(), 1);
        assert_eq!(database.tool_buckets(None, None).unwrap().len(), 2);
    }

    #[test]
    fn pruning_tool_calls_keeps_buckets_at_the_cutoff() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        record_tool(&database, CWD, ToolOutcome::Ok, 1);
        record_tool_at(&database, BUCKET_SECONDS as i64, CWD, ToolOutcome::Ok, 1);

        assert_eq!(
            database
                .prune_tool_calls_before(BUCKET_SECONDS as i64)
                .unwrap(),
            1
        );
        assert_eq!(database.tool_buckets(None, None).unwrap().len(), 1);
    }

    #[test_case(false; "disjoint")]
    #[test_case(true; "colliding")]
    fn relocation_moves_tool_activity_with_the_spend(collision: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        record_tool(&database, CWD, ToolOutcome::Ok, 40);
        record_tool(&database, CWD, ToolOutcome::Denied, 4);
        if collision {
            record_tool(&database, RELOCATION_DESTINATION, ToolOutcome::Ok, 60);
        }

        let result = database
            .relocate_project_usage(CWD, RELOCATION_DESTINATION)
            .unwrap();

        assert_eq!(result.tool_buckets_moved, 2);
        assert_eq!(result.tool_buckets_merged, usize::from(collision));
        assert!(database.tool_buckets(None, Some(CWD)).unwrap().is_empty());
        let moved = database
            .tool_buckets(None, Some(RELOCATION_DESTINATION))
            .unwrap();
        let ok = moved
            .iter()
            .find(|bucket| bucket.outcome == ToolOutcome::Ok)
            .unwrap();
        assert_eq!(ok.calls, 1 + u64::from(collision));
        assert_eq!(
            ok.latency.percentile(1.0),
            Some(if collision {
                P95_OF_60_MS
            } else {
                P95_OF_40_MS
            })
        );
    }

    #[test]
    fn a_sessions_tool_usage_survives_a_save_and_load() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.add_tool_usage(TOOL_NAME, TOOL_SOURCE, ToolOutcome::Ok, 30, TOOL_TOKENS);
        session.add_tool_usage(TOOL_NAME, TOOL_SOURCE, ToolOutcome::Ok, 10, TOOL_TOKENS);
        session.add_tool_usage(TOOL_NAME, TOOL_SOURCE, ToolOutcome::Denied, 2, 0);
        let id = session.id;
        database.save(&session, None).unwrap();

        let loaded: TestSession = database.load(id).unwrap();
        let usage = loaded.tool_usage();
        assert_eq!(usage.len(), 2, "{OUTCOME_SPLITS_ROWS}");
        let ok = usage
            .iter()
            .find(|row| row.outcome == ToolOutcome::Ok)
            .unwrap();
        assert_eq!(ok.calls, 2);
        assert_eq!(ok.duration_ms, 40);
        assert_eq!(ok.tokens, u64::from(TOOL_TOKENS) * 2);
        assert_eq!(ok.latency.percentile(1.0), Some(P95_OF_30_MS));
    }

    fn used_website(blocked_by: Option<SpaceId>) -> ItemUse {
        ItemUse {
            kind: "websites".into(),
            item: "docs.rs".into(),
            blocked_by,
        }
    }

    #[test]
    fn uses_survive_a_save_and_load() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let uses = BTreeSet::from([used_website(None), used_website(Some(spaces::GENERAL))]);
        for used in &uses {
            session.add_use(used.clone());
        }
        database.save(&session, None).unwrap();

        let loaded: TestSession = database.load(session.id).unwrap();
        database.delete(session.id, None).unwrap();

        assert_eq!(loaded.uses(), &uses);
        let left: i64 = database
            .connection
            .query_row("SELECT count(*) FROM session_uses", [], |row| row.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn a_new_use_alone_is_saved() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.add_use(used_website(None));
        let cursor = database.save(&session, None).unwrap();
        let saved = session.revision();

        session.add_use(used_website(None));
        assert_eq!(session.revision(), saved, "a repeated use needs no save");
        session.add_use(used_website(Some(spaces::GENERAL)));
        assert_ne!(session.revision(), saved, "a new use needs one");
        database.save(&session, Some(&cursor)).unwrap();

        let loaded: TestSession = database.load(session.id).unwrap();
        assert_eq!(loaded.uses(), session.uses());
    }

    #[test]
    fn forgetting_a_session_keeps_the_project_tool_history() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.add_tool_usage(TOOL_NAME, TOOL_SOURCE, ToolOutcome::Ok, 1, TOOL_TOKENS);
        let id = session.id;
        database.save(&session, None).unwrap();
        record_tool(&database, CWD, ToolOutcome::Ok, 1);

        database.delete(id, None).unwrap();

        assert_eq!(
            database.tool_buckets(None, None).unwrap().len(),
            1,
            "{TOOL_HISTORY_OUTLIVES_SESSION}"
        );
    }

    #[test_case(false; "disjoint")]
    #[test_case(true; "colliding")]
    fn project_usage_relocation_preserves_full_key_and_every_measure(collision: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let entries = [
            ledger_entry(CWD),
            LedgerEntry {
                bucket_start: BUCKET_SECONDS as i64,
                ..ledger_entry(CWD)
            },
            LedgerEntry {
                provider: OTHER_LEDGER_PROVIDER,
                ..ledger_entry(CWD)
            },
            LedgerEntry {
                provider_account: LEDGER_PROVIDER_ACCOUNT,
                ..ledger_entry(CWD)
            },
            LedgerEntry {
                model: OTHER_LEDGER_MODEL,
                ..ledger_entry(CWD)
            },
            LedgerEntry {
                purpose: LedgerPurpose::Goal,
                ..ledger_entry(CWD)
            },
            LedgerEntry {
                ephemeral: true,
                ..ledger_entry(CWD)
            },
            LedgerEntry {
                subscription: true,
                ..ledger_entry(CWD)
            },
        ];
        for mut entry in entries {
            database.record_usage(&entry).unwrap();
            entry.cost = None;
            database.record_usage(&entry).unwrap();
            entry.cost = Some(0.0);
            database.record_usage(&entry).unwrap();
        }
        if collision {
            database
                .record_usage(&ledger_entry(RELOCATION_DESTINATION))
                .unwrap();
        }
        for cwd in [RELOCATION_NESTED, MISSING_LEGACY_CWD] {
            database.record_usage(&ledger_entry(cwd)).unwrap();
        }
        let before = database.usage_buckets(None).unwrap();
        let result = database
            .relocate_project_usage(CWD, RELOCATION_DESTINATION)
            .unwrap();
        assert_eq!(
            result,
            ProjectUsageRelocation {
                buckets_moved: 8,
                buckets_merged: usize::from(collision),
                ..ProjectUsageRelocation::default()
            }
        );
        let after = database.usage_buckets(None).unwrap();
        assert!(!after.iter().any(|row| row.cwd == CWD));
        assert_eq!(after.len(), before.len() - result.buckets_merged);
        for source in before.iter().filter(|row| row.cwd == CWD) {
            let mut expected = source.clone();
            expected.cwd = RELOCATION_DESTINATION.into();
            expected.project = RELOCATION_DESTINATION.into();
            expected.worktree = RELOCATION_DESTINATION.into();
            if let Some(destination) = before.iter().find(|row| {
                row.cwd == RELOCATION_DESTINATION
                    && row.bucket_start == source.bucket_start
                    && row.provider == source.provider
                    && row.provider_account == source.provider_account
                    && row.model == source.model
                    && row.purpose == source.purpose
                    && row.ephemeral == source.ephemeral
                    && row.subscription == source.subscription
            }) {
                expected.input += destination.input;
                expected.output += destination.output;
                expected.cache_creation += destination.cache_creation;
                expected.cache_read += destination.cache_read;
                expected.cost += destination.cost;
                expected.priced_turns += destination.priced_turns;
                expected.unpriced_turns += destination.unpriced_turns;
            }
            assert!(after.contains(&expected));
        }
        for row in before
            .iter()
            .filter(|row| row.cwd != CWD && row.cwd != RELOCATION_DESTINATION)
        {
            assert!(after.contains(row));
        }
        assert_eq!(
            database
                .relocate_project_usage(CWD, RELOCATION_DESTINATION)
                .unwrap(),
            ProjectUsageRelocation::default()
        );
        assert_eq!(
            database
                .relocate_project_usage(RELOCATION_DESTINATION, RELOCATION_DESTINATION)
                .unwrap(),
            ProjectUsageRelocation::default()
        );
        assert_eq!(database.usage_buckets(None).unwrap(), after);
    }

    #[test_case("", RELOCATION_DESTINATION; "empty_source")]
    #[test_case("relative", RELOCATION_DESTINATION; "relative_source")]
    #[test_case("/source\0", RELOCATION_DESTINATION; "nul_source")]
    #[test_case(CWD, ""; "empty_destination")]
    #[test_case(CWD, "relative"; "relative_destination")]
    #[test_case(CWD, "/destination\0"; "nul_destination")]
    fn project_usage_relocation_rejects_invalid_paths(source: &str, destination: &str) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let before = seed_colliding_usage(&database);
        assert!(matches!(
            database.relocate_project_usage(source, destination),
            Err(SessionError::InvalidRelocationSource | SessionError::InvalidRelocationDestination)
        ));
        assert_eq!(database.usage_buckets(None).unwrap(), before);
    }

    #[test_case(false, false, false, true; "single")]
    #[test_case(true, false, false, true; "bulk_optout")]
    #[test_case(true, true, false, true; "bulk_inclusive")]
    #[test_case(true, true, true, true; "same_directory")]
    #[test_case(true, true, false, false; "bulk_empty_ledger")]
    fn session_relocation_reports_usage_only_for_actual_inclusive_bulk(
        bulk: bool,
        include_usage: bool,
        same: bool,
        has_usage: bool,
    ) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        let before = if has_usage {
            seed_colliding_usage(&database)
        } else {
            Vec::new()
        };
        let mut request = relocation_request(&database, CWD, bulk);
        request.include_project_usage = include_usage;
        if same {
            request.destination = CWD.into();
        }
        let result = database.relocate_sessions(&request).unwrap();
        assert_eq!(result.sessions_moved, usize::from(!same));
        if include_usage && !same {
            assert_eq!(
                result.project_usage,
                Some(ProjectUsageRelocation {
                    buckets_moved: usize::from(has_usage),
                    buckets_merged: usize::from(has_usage),
                    ..ProjectUsageRelocation::default()
                })
            );
            assert!(
                !database
                    .usage_buckets(None)
                    .unwrap()
                    .iter()
                    .any(|row| row.cwd == CWD)
            );
        } else {
            assert_eq!(result.project_usage, None);
            assert_eq!(database.usage_buckets(None).unwrap(), before);
        }
    }

    #[test_case(false; "empty_selection")]
    #[test_case(true; "last_surviving_session")]
    fn project_usage_requires_explicit_bulk_source(has_session: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        if has_session {
            database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        }
        let before = seed_colliding_usage(&database);
        let mut request = relocation_request(&database, CWD, false);
        request.include_project_usage = true;
        assert!(matches!(
            database.relocate_sessions(&request),
            Err(SessionError::ProjectUsageRequiresSource)
        ));
        assert_eq!(
            database.local_session_locations().unwrap(),
            request.sessions
        );
        assert_eq!(database.usage_buckets(None).unwrap(), before);
    }

    #[test]
    fn empty_bulk_does_not_repair_usage_without_sessions() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let before = seed_colliding_usage(&database);
        let request = relocation_request(&database, CWD, true);
        assert_eq!(
            database.relocate_sessions(&request).unwrap(),
            SessionRelocationResult::default()
        );
        assert_eq!(database.usage_buckets(None).unwrap(), before);
    }

    #[test_case(false; "insert")]
    #[test_case(true; "update")]
    fn failed_usage_contribution_rolls_back_before_retry(existing: bool) {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        let entry = ledger_entry(CWD);
        if existing {
            database.record_usage(&entry).unwrap();
        }
        let before = database.usage_buckets(None).unwrap();
        let operation = if existing { "UPDATE" } else { "INSERT" };
        database.connection.execute_batch(&format!(
            "CREATE TRIGGER usage_failure AFTER {operation} ON usage_ledger BEGIN SELECT RAISE(FAIL, '{RELOCATION_FAILURE}'); END"
        )).unwrap();
        assert!(
            database
                .record_usage(&entry)
                .unwrap_err()
                .to_string()
                .contains(RELOCATION_FAILURE)
        );
        assert_eq!(database.usage_buckets(None).unwrap(), before);
        database
            .connection
            .execute_batch("DROP TRIGGER usage_failure")
            .unwrap();
        database.record_usage(&entry).unwrap();
        let after = database.usage_buckets(None).unwrap();
        assert_eq!(
            after[0].input,
            entry.usage.input * (1 + u64::from(existing))
        );
        assert_eq!(after[0].priced_turns, 1 + u64::from(existing));
    }

    #[test]
    fn project_usage_overflow_rolls_back_without_clamping() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        seed_colliding_usage(&database);
        database
            .connection
            .execute(
                "UPDATE usage_ledger SET input_tokens = ?1 WHERE cwd = ?2",
                params![i64::MAX, RELOCATION_DESTINATION],
            )
            .unwrap();
        let before = database.usage_buckets(None).unwrap();
        assert!(matches!(
            database.relocate_project_usage(CWD, RELOCATION_DESTINATION),
            Err(SessionError::Sqlite(_))
        ));
        assert_eq!(database.usage_buckets(None).unwrap(), before);
    }

    #[test]
    fn project_usage_source_delete_failure_rolls_back_merge() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let before = seed_colliding_usage(&database);
        database.connection.execute_batch(&format!(
            "CREATE TRIGGER usage_failure AFTER DELETE ON usage_ledger BEGIN SELECT RAISE(FAIL, '{RELOCATION_FAILURE}'); END"
        )).unwrap();
        assert!(
            database
                .relocate_project_usage(CWD, RELOCATION_DESTINATION)
                .unwrap_err()
                .to_string()
                .contains(RELOCATION_FAILURE)
        );
        assert_eq!(database.usage_buckets(None).unwrap(), before);
        database
            .connection
            .execute_batch("DROP TRIGGER usage_failure")
            .unwrap();
        assert_eq!(
            database
                .relocate_project_usage(CWD, RELOCATION_DESTINATION)
                .unwrap(),
            ProjectUsageRelocation {
                buckets_moved: 1,
                buckets_merged: 1,
                ..ProjectUsageRelocation::default()
            }
        );
    }

    #[test_case(PermissionMode::Ask; "ask")]
    #[test_case(PermissionMode::Auto; "auto")]
    #[test_case(PermissionMode::Yolo; "yolo")]
    fn relocation_preserves_payloads_activity_and_binding_and_detaches_source_policy(
        permission_mode: PermissionMode,
    ) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, MISSING_LEGACY_CWD);
        session.push_message(TestMessage(RELOCATION_DRAFT.into()));
        session.insert_tool_output(SMALL_OUTPUT_ID.into(), json!({"path": RELOCATION_PLAN}));
        session.set_subagent_messages(
            SMALL_OUTPUT_ID.into(),
            vec![TestMessage(RELOCATION_DRAFT.into())],
        );
        session.set_subagents(vec![stored_subagent(
            SMALL_OUTPUT_ID,
            StoredSubagentOutcome::Done,
        )]);
        session.token_usage = json!({"input": 25});
        session.meta.input_draft = Some(RELOCATION_DRAFT.into());
        session.meta.plan_path = Some(RELOCATION_PLAN.into());
        session.meta.plan_written = true;
        session.meta.permission_mode = Some(permission_mode);
        session.meta.record_coverage = Some(RecordCoverage {
            store: RELOCATION_STORE.into(),
            since: None,
        });
        database.save(&session, None).unwrap();
        database
            .connection
            .execute(
                "UPDATE sessions SET metadata = json_set(metadata, '$.future_field', ?1, \
             '$.structured_permission_rules', json('[{\"future_rule\":true}]')) WHERE id = ?2",
                params![RELOCATION_DRAFT, session.id.as_bytes().as_slice()],
            )
            .unwrap();
        let before = root_on(&database.connection, session.id).unwrap();
        let request = relocation_request(&database, MISSING_LEGACY_CWD, false);

        assert_eq!(
            database.relocate_sessions(&request).unwrap().sessions_moved,
            1
        );

        let after = root_on(&database.connection, session.id).unwrap();
        assert_eq!(after.cwd, RELOCATION_DESTINATION);
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(after.created_at, before.created_at);
        assert_eq!(after.write_version, before.write_version + 1);
        assert_eq!(after.token_usage, before.token_usage);
        assert_eq!(after.workspace_binding, before.workspace_binding);
        let metadata: Value = serde_json::from_str(&after.metadata).unwrap();
        assert_eq!(metadata["future_field"], RELOCATION_DRAFT);
        for field in RELOCATION_WORKSPACE_FIELDS
            .iter()
            .chain(&RELOCATION_PLAN_FIELDS)
        {
            assert!(metadata.get(field).is_none());
        }
        let loaded: TestSession = database.load(session.id).unwrap();
        assert_eq!(loaded.messages(), session.messages());
        assert_eq!(loaded.tool_outputs(), session.tool_outputs());
        assert_eq!(loaded.subagent_messages(), session.subagent_messages());
        assert_eq!(loaded.subagents(), session.subagents());
        assert_eq!(loaded.meta.input_draft, session.meta.input_draft);
        assert!(loaded.meta.permission_mode.is_none());
        assert!(loaded.meta.record_coverage.is_none());
        assert_eq!(
            after.logical_bytes + before.metadata.len(),
            before.logical_bytes + after.metadata.len()
        );
    }

    #[test]
    fn a_relocation_that_keeps_the_plan_detaches_only_directory_policy() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, MISSING_LEGACY_CWD);
        session.meta.plan_path = Some(RELOCATION_PLAN.into());
        session.meta.plan_written = true;
        session.meta.permission_mode = Some(PermissionMode::Yolo);
        database.save(&session, None).unwrap();
        let request = SessionRelocation {
            keep_plan: true,
            ..relocation_request(&database, MISSING_LEGACY_CWD, false)
        };

        database.relocate_sessions(&request).unwrap();

        let loaded: TestSession = database.load(session.id).unwrap();
        assert_eq!(loaded.meta.plan_path.as_deref(), Some(RELOCATION_PLAN));
        assert!(loaded.meta.plan_written);
        assert_eq!(loaded.meta.permission_mode, None);
    }

    #[test_case(false; "explicit_current_only")]
    #[test_case(true; "exact_bulk_includes_closed")]
    fn relocation_reconciles_source_tabs_without_replacing_destination(bulk: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let current = TestSession::new(MODEL, CWD);
        let closed = TestSession::new(MODEL, CWD);
        let donor = TestSession::new(MODEL, RELOCATION_DESTINATION);
        let nested = TestSession::new(MODEL, RELOCATION_NESTED);
        for session in [&current, &closed, &donor, &nested] {
            database.save(session, None).unwrap();
        }
        let before = database.local_session_locations().unwrap();
        let source_tabs = WorkspaceTabs {
            open: vec![current.id, closed.id],
            focused: Some(current.id),
        };
        let destination_tabs = WorkspaceTabs {
            open: vec![donor.id],
            focused: Some(donor.id),
        };
        write_workspace_tabs(&state_dir, Path::new(CWD), &source_tabs).unwrap();
        write_workspace_tabs(
            &state_dir,
            Path::new(RELOCATION_DESTINATION),
            &destination_tabs,
        )
        .unwrap();
        let mut request = relocation_request(&database, CWD, bulk);
        if !bulk {
            request.sessions.retain(|session| session.id == current.id);
        }

        assert_eq!(
            database.relocate_sessions(&request).unwrap().sessions_moved,
            request.sessions.len()
        );

        let after = database.local_session_locations().unwrap();
        assert_eq!(
            before.iter().map(|row| row.id).collect::<Vec<_>>(),
            after.iter().map(|row| row.id).collect::<Vec<_>>()
        );
        for original in before {
            let actual = after.iter().find(|row| row.id == original.id).unwrap();
            if request.sessions.iter().any(|row| row.id == original.id) {
                assert_eq!(actual.cwd, RELOCATION_DESTINATION);
                assert_eq!(actual.updated_at, original.updated_at);
                assert_eq!(actual.write_version, original.write_version + 1);
            } else {
                assert_eq!(actual, &original);
            }
        }
        let remaining = if bulk { Vec::new() } else { vec![closed.id] };
        assert_eq!(
            read_workspace_tabs(&state_dir, Path::new(CWD)).unwrap(),
            Some(WorkspaceTabs {
                focused: remaining.first().copied(),
                open: remaining,
            })
        );
        assert_eq!(
            read_workspace_tabs(&state_dir, Path::new(RELOCATION_DESTINATION)).unwrap(),
            Some(destination_tabs)
        );
    }

    #[test_case(false, true; "new_member")]
    #[test_case(true, false; "deleted_member")]
    #[test_case(true, true; "same_count_different_members")]
    fn relocation_bulk_revalidates_membership_from_another_connection(delete: bool, insert: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let usage_before = seed_colliding_usage(&database);
        let first = TestSession::new(MODEL, CWD);
        let second = TestSession::new(MODEL, CWD);
        database.save(&first, None).unwrap();
        database.save(&second, None).unwrap();
        let request = relocation_request(&database, CWD, true);
        let mut other = SessionDatabase::open(&state_dir).unwrap();
        if delete {
            other.delete(second.id, None).unwrap();
        }
        if insert {
            other.save(&TestSession::new(MODEL, CWD), None).unwrap();
        }
        let before = database.local_session_locations().unwrap();
        assert!(matches!(
            database.relocate_sessions(&request),
            Err(SessionError::RelocationSelectionChanged)
        ));
        assert_eq!(database.local_session_locations().unwrap(), before);
        assert_eq!(database.usage_buckets(None).unwrap(), usage_before);
    }

    #[test_case(false, false; "version_conflict_after_first_update")]
    #[test_case(true, false; "missing_id_after_first_update")]
    #[test_case(false, true; "bulk_version_conflict_after_first_update")]
    fn relocation_selection_failure_rolls_back_prior_rows(missing: bool, bulk: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let usage_before = seed_colliding_usage(&database);
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        let mut request = relocation_request(&database, CWD, bulk);
        if missing {
            request.sessions[1].id = SessionId::generate();
        } else {
            let mut other = SessionDatabase::open(&state_dir).unwrap();
            let mut changed: TestSession = other.load(request.sessions[1].id).unwrap();
            changed.set_title(RELOCATION_DRAFT.into());
            other.save(&changed, None).unwrap();
        }
        let before = database.local_session_locations().unwrap();
        let error = database.relocate_sessions(&request).unwrap_err();
        if missing {
            assert!(matches!(
                error,
                SessionError::Storage(StorageError::NotFound(_))
            ));
        } else {
            assert!(matches!(
                error,
                SessionError::ConcurrentSessionWriter { .. }
            ));
        }
        assert_eq!(database.local_session_locations().unwrap(), before);
        assert_eq!(database.usage_buckets(None).unwrap(), usage_before);
    }

    #[test_case(Some(LEDGER_TABLE); "ledger_failure")]
    #[test_case(None; "session_failure")]
    #[test_case(Some(CWD); "source_layout_failure")]
    #[test_case(Some(RELOCATION_DESTINATION); "destination_layout_failure")]
    fn relocation_database_failure_rolls_back_sessions_and_tabs(failure_scope: Option<&str>) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        let usage_before = seed_colliding_usage(&database);
        let request = relocation_request(&database, CWD, true);
        let tabs = WorkspaceTabs {
            open: request.sessions.iter().map(|session| session.id).collect(),
            focused: Some(request.sessions[0].id),
        };
        write_workspace_tabs(&state_dir, Path::new(CWD), &tabs).unwrap();
        let donor = TestSession::new(MODEL, RELOCATION_DESTINATION);
        database.save(&donor, None).unwrap();
        let destination_tabs = WorkspaceTabs {
            open: vec![donor.id],
            focused: Some(donor.id),
        };
        write_workspace_tabs(
            &state_dir,
            Path::new(RELOCATION_DESTINATION),
            &destination_tabs,
        )
        .unwrap();
        let trigger = if failure_scope == Some(LEDGER_TABLE) {
            format!(
                "CREATE TRIGGER relocation_failure AFTER UPDATE ON usage_ledger BEGIN SELECT RAISE(FAIL, '{RELOCATION_FAILURE}'); END"
            )
        } else if let Some(scope) = failure_scope {
            format!(
                "CREATE TRIGGER relocation_failure BEFORE UPDATE ON state WHEN OLD.scope = '{}' \
                 AND NOT EXISTS(SELECT 1 FROM usage_ledger WHERE cwd = '{CWD}') \
                 BEGIN SELECT RAISE(ABORT, '{RELOCATION_FAILURE}'); END",
                project_scope(Path::new(scope))
            )
        } else {
            format!(
                "CREATE TRIGGER relocation_failure BEFORE UPDATE ON sessions WHEN OLD.id = X'{}' BEGIN SELECT RAISE(ABORT, '{RELOCATION_FAILURE}'); END",
                request.sessions[1]
                    .id
                    .as_bytes()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            )
        };
        database.connection.execute_batch(&trigger).unwrap();
        let before = database.local_session_locations().unwrap();
        assert!(
            database
                .relocate_sessions_with_tabs(&request, &Some(tabs.clone()))
                .unwrap_err()
                .to_string()
                .contains(RELOCATION_FAILURE)
        );
        assert_eq!(database.local_session_locations().unwrap(), before);
        assert_eq!(database.usage_buckets(None).unwrap(), usage_before);
        assert_eq!(
            read_workspace_tabs(&state_dir, Path::new(CWD)).unwrap(),
            Some(tabs)
        );
        assert_eq!(
            read_workspace_tabs(&state_dir, Path::new(RELOCATION_DESTINATION)).unwrap(),
            Some(destination_tabs)
        );
    }

    #[test_case(false, false; "delta_snapshot")]
    #[test_case(true, false; "full_snapshot")]
    #[test_case(true, true; "cursorless_snapshot")]
    fn relocation_rejects_old_lineage_saves_and_allows_reloaded_lineage(
        full: bool,
        cursorless: bool,
    ) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let (mut stale, cursor): (TestSession, _) = database.load_with_cursor(session.id).unwrap();
        let request = relocation_request(&database, CWD, false);
        database.relocate_sessions(&request).unwrap();
        if full {
            stale.replace_messages(vec![TestMessage(RELOCATION_DRAFT.into())]);
        } else {
            stale.push_message(TestMessage(RELOCATION_DRAFT.into()));
        }
        assert!(matches!(
            database.save(&stale, (!cursorless).then_some(&cursor)),
            Err(SessionError::ConcurrentSessionWriter { .. })
        ));
        assert!(matches!(
            database.relocate_sessions(&request),
            Err(SessionError::ConcurrentSessionWriter { .. })
        ));
        let (mut reloaded, new_cursor): (TestSession, _) =
            database.load_with_cursor(session.id).unwrap();
        assert!(!cursor.shares_lineage(&reloaded));
        reloaded.push_message(TestMessage(RELOCATION_DRAFT.into()));
        database.save(&reloaded, Some(&new_cursor)).unwrap();
        assert_eq!(
            root_on(&database.connection, session.id).unwrap().cwd,
            RELOCATION_DESTINATION
        );
    }

    /// A moving session's own revert would be stranded, and another session's
    /// file revert leaves the checkout reverted. Another session's
    /// conversation revert is its own history, so the move goes ahead.
    #[test_case(false, CONVERSATION_REVERT, true; "own_conversation_revert")]
    #[test_case(false, FILE_REVERT, true; "own_file_revert")]
    #[test_case(true, FILE_REVERT, true; "sibling_file_revert")]
    #[test_case(true, CONVERSATION_REVERT, false; "sibling_conversation_revert")]
    fn relocation_blocks_only_the_reverts_a_move_could_strand(
        sibling: bool,
        pending: &str,
        blocked: bool,
    ) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let request = relocation_request(&database, CWD, false);
        let reverted = if sibling {
            let sibling = TestSession::new(MODEL, CWD);
            database.save(&sibling, None).unwrap();
            sibling.id
        } else {
            session.id
        };
        database.connection.execute("UPDATE sessions SET metadata = json_set(metadata, '$.pending_revert', json(?1)) WHERE id = ?2", params![pending, reverted.as_bytes().as_slice()]).unwrap();
        let before = database.local_session_locations().unwrap();

        assert_eq!(
            database
                .relocation_revert_blocker(CWD, &[session.id])
                .unwrap(),
            blocked.then_some(reverted)
        );
        let result = database.relocate_sessions(&request);

        if blocked {
            assert!(
                matches!(result, Err(SessionError::RelocationBlocked { id, reason: RELOCATION_PENDING_REVERT }) if id == reverted)
            );
            assert_eq!(database.local_session_locations().unwrap(), before);
        } else {
            result.unwrap();
            assert_eq!(
                root_on(&database.connection, session.id).unwrap().cwd,
                RELOCATION_DESTINATION
            );
        }
    }

    /// A session already at the destination keeps its revert to itself, as it
    /// would if a new session started there.
    #[test_case(CONVERSATION_REVERT; "conversation_revert")]
    #[test_case(FILE_REVERT; "file_revert")]
    fn relocation_ignores_pending_reverts_at_its_destination(pending: &str) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let moving = TestSession::new(MODEL, CWD);
        database.save(&moving, None).unwrap();
        let resident = TestSession::new(MODEL, RELOCATION_DESTINATION);
        database.save(&resident, None).unwrap();
        database.connection.execute("UPDATE sessions SET metadata = json_set(metadata, '$.pending_revert', json(?1)) WHERE id = ?2", params![pending, resident.id.as_bytes().as_slice()]).unwrap();
        let request = relocation_request(&database, CWD, false);

        database.relocate_sessions(&request).unwrap();

        assert_eq!(
            root_on(&database.connection, moving.id).unwrap().cwd,
            RELOCATION_DESTINATION
        );
    }

    #[test_case(false; "waiting")]
    #[test_case(true; "running_blocks")]
    fn relocation_interrupts_waiting_hook_firings_or_waits_for_a_running_one(running: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .upsert_hook_binding(&HookArming {
                session_id: session.id,
                hook: RELOCATION_HOOK_NAME.into(),
                digest: RELOCATION_DIGEST.into(),
                origin: HookOrigin::Manual,
                armed: true,
                args: EMPTY_JSON_OBJECT.into(),
                registration: RELOCATION_DIGEST.into(),
                authorization: EMPTY_JSON_OBJECT.into(),
                expires_ms: None,
            })
            .unwrap();
        database
            .insert_hook_firing(&NewHookFiring {
                fire_id: RELOCATION_FIRING.into(),
                session_id: session.id,
                hook: RELOCATION_HOOK_NAME.into(),
                digest: RELOCATION_DIGEST.into(),
                registration: RELOCATION_DIGEST.into(),
                trigger: HookTrigger::MessageReceived,
                trigger_index: 0,
                event: EMPTY_JSON_OBJECT.into(),
                event_key: None,
            })
            .unwrap();
        if running {
            database.start_hook_firing(RELOCATION_FIRING).unwrap();
        }
        let request = relocation_request(&database, CWD, false);

        let result = database.relocate_sessions(&request);

        let firing = database
            .load_hook_firing(RELOCATION_FIRING)
            .unwrap()
            .unwrap()
            .firing
            .summary;
        let armed = database
            .load_hook_binding(session.id, RELOCATION_HOOK_NAME)
            .unwrap()
            .unwrap()
            .armed;
        if running {
            assert!(matches!(
                result,
                Err(SessionError::RelocationBlocked {
                    reason: RELOCATION_HOOK,
                    ..
                })
            ));
            assert_eq!(
                database.local_session_locations().unwrap(),
                request.sessions,
                "{RELOCATION_HOOK_UNCHANGED}"
            );
            assert_eq!(
                (firing.status, armed),
                (HookFiringStatus::Running, true),
                "{RELOCATION_HOOK_UNCHANGED}"
            );
        } else {
            assert_eq!(result.unwrap().sessions_moved, 1);
            assert_eq!(
                (firing.status, firing.reason.as_deref(), armed),
                (
                    HookFiringStatus::Interrupted,
                    Some(INTERRUPTED_BY_RELOCATION),
                    true
                ),
                "{RELOCATION_SETTLES_HOOKS}"
            );
        }
    }

    #[test]
    fn relocation_noops_and_duplicate_or_changed_cwd_requests_are_safe() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        let before = database.local_session_locations().unwrap();
        let mut request = relocation_request(&database, CWD, true);
        request.destination = CWD.into();
        let tabs = WorkspaceTabs {
            open: vec![request.sessions[0].id],
            focused: Some(request.sessions[0].id),
        };
        write_workspace_tabs(&state_dir, Path::new(CWD), &tabs).unwrap();
        assert_eq!(
            database
                .relocate_sessions_with_tabs(&request, &Some(WorkspaceTabs::default()))
                .unwrap(),
            SessionRelocationResult::default()
        );
        assert_eq!(
            read_workspace_tabs(&state_dir, Path::new(CWD)).unwrap(),
            Some(tabs)
        );
        assert_eq!(database.local_session_locations().unwrap(), before);
        request.sessions.push(request.sessions[0].clone());
        assert!(matches!(
            database.relocate_sessions(&request),
            Err(SessionError::RelocationSelectionChanged)
        ));
        request.sessions.pop();
        request.sessions[0].cwd = MISSING_LEGACY_CWD.into();
        assert!(matches!(
            database.relocate_sessions(&request),
            Err(SessionError::RelocationSelectionChanged)
        ));
        request.sessions.clear();
        assert!(matches!(
            database.relocate_sessions(&request),
            Err(SessionError::RelocationSelectionChanged)
        ));
        request.source_cwd = Some(MISSING_LEGACY_CWD.into());
        assert_eq!(
            database.relocate_sessions(&request).unwrap(),
            SessionRelocationResult::default()
        );
        request.source_cwd = None;
        request.include_project_usage = false;
        assert_eq!(
            database.relocate_sessions(&request).unwrap(),
            SessionRelocationResult::default()
        );
        assert_eq!(database.local_session_locations().unwrap(), before);
    }

    #[test]
    fn local_session_pages_run_newest_first() {
        const OTHER_CWD: &str = "/elsewhere";
        const PAGE: usize = 2;
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut saved = Vec::new();
        for (updated_at, cwd) in [(1, CWD), (3, OTHER_CWD), (3, CWD), (2, CWD)] {
            let mut session = TestSession::new(MODEL, cwd);
            session.updated_at = updated_at;
            database.save(&session, None).unwrap();
            saved.push(session);
        }
        let mut expected: Vec<_> = saved
            .iter()
            .filter(|session| session.cwd == CWD)
            .map(|session| (session.updated_at, session.id))
            .collect();
        expected.sort_unstable_by(|left, right| right.cmp(left));

        let first = database
            .local_session_page(Some(CWD), false, None, PAGE)
            .unwrap();
        let last = first.last().map(SessionListing::key);
        let second = database
            .local_session_page(Some(CWD), false, last.as_ref(), PAGE)
            .unwrap();
        let paged: Vec<_> = first
            .iter()
            .chain(&second)
            .map(|row| (row.updated_at, row.id))
            .collect();

        assert_eq!(paged, expected);
        assert!(first.iter().chain(&second).all(|row| row.model == MODEL));
        assert_eq!(
            database
                .local_session_page(None, false, None, saved.len() + 1)
                .unwrap()
                .len(),
            saved.len()
        );
    }

    /// Paging one row at a time visits the pinned sessions first in their
    /// place, ties newest first, then the rest newest first; archived ones
    /// only page on their own.
    #[test]
    fn local_session_pages_list_pins_first_and_archived_apart() {
        const PINS_FIRST: &str = "pinned sessions lead in their place";
        const ARCHIVED_APART: &str = "archived sessions page on their own";
        const KEY_ORDER_AGREES: &str = "the query pages in the order ListingKey sorts in";
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let placed: [(u64, Option<i64>, bool); 7] = [
            (9, None, false),
            (1, Some(1), false),
            (2, Some(0), false),
            (5, None, false),
            (3, Some(1), false),
            (7, None, true),
            (8, Some(0), true),
        ];
        for (updated_at, pin_order, archived) in placed {
            let mut session = TestSession::new(MODEL, CWD);
            session.updated_at = updated_at;
            database.save(&session, None).unwrap();
            if let Some(order) = pin_order {
                database.set_pin(session.id, Pin::At(order)).unwrap();
            }
            database.set_archived(session.id, archived).unwrap();
        }
        let walk = |archived: bool| {
            let mut visited = Vec::new();
            let mut after = None;
            loop {
                let page = database
                    .local_session_page(None, archived, after.as_ref(), 1)
                    .unwrap();
                let Some(row) = page.first() else {
                    assert!(visited.is_sorted(), "{KEY_ORDER_AGREES}");
                    break visited
                        .iter()
                        .map(|key: &ListingKey| (key.updated_at, key.pin_order))
                        .collect::<Vec<_>>();
                };
                after = Some(row.key());
                visited.push(row.key());
            }
        };

        assert_eq!(
            walk(false),
            [
                (2, Some(0)),
                (3, Some(1)),
                (1, Some(1)),
                (9, None),
                (5, None)
            ],
            "{PINS_FIRST}"
        );
        assert_eq!(walk(true), [(8, Some(0)), (7, None)], "{ARCHIVED_APART}");
    }

    #[test]
    fn a_saved_workspace_identity_cannot_be_replaced() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let cursor = database.save(&session, None).unwrap();
        session.workspace_binding = Some(Box::new(StoredWorkspaceBinding::local_from_cwd(
            RELOCATION_DESTINATION,
        )));

        assert!(matches!(
            database.save(&session, Some(&cursor)),
            Err(SessionError::WorkspaceIdentityImmutable)
        ));
    }

    #[test]
    fn database_round_trip_and_delta_append() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("one".into()));
        let cursor = database.save(&session, None).unwrap();
        session.push_message(TestMessage("two".into()));

        let cursor = database.save(&session, Some(&cursor)).unwrap();
        let (loaded, loaded_cursor) = database
            .load_with_cursor::<TestMessage, Value, Value>(session.id)
            .unwrap();

        assert_eq!(loaded.messages(), session.messages());
        assert_eq!(cursor.write_version(), loaded_cursor.write_version());
        let rows: i64 = database
            .connection
            .query_row("SELECT count(*) FROM main_history_items", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 2);
    }

    #[test]
    fn subagent_outcomes_round_trip() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let subagents = vec![
            stored_subagent("unknown", StoredSubagentOutcome::Unknown),
            stored_subagent("done", StoredSubagentOutcome::Done),
            stored_subagent("killed", StoredSubagentOutcome::Killed),
            stored_subagent("error", StoredSubagentOutcome::Error),
        ];
        session.set_subagents(subagents.clone());

        database.save(&session, None).unwrap();

        let mut statement = database
            .connection
            .prepare("SELECT outcome FROM subagents ORDER BY ordinal")
            .unwrap();
        let stored = statement
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            stored,
            ["unknown", "done", "killed", "error"].map(|outcome| Some(outcome.to_owned()))
        );
        drop(statement);
        let loaded = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        assert_eq!(loaded.subagents(), subagents);
    }

    #[test]
    fn repeated_updates_keep_one_canonical_state() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("message".into()));
        session.insert_tool_output("tool".into(), json!({"text": "initial"}));
        let mut cursor = database.save(&session, None).unwrap();

        for update in 0..1000 {
            session.set_title(format!("title {update}"));
            cursor = database.save(&session, Some(&cursor)).unwrap();
        }

        let session_rows: i64 = database
            .connection
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        let history_rows: i64 = database
            .connection
            .query_row("SELECT count(*) FROM main_history_items", [], |row| {
                row.get(0)
            })
            .unwrap();
        let output_rows: i64 = database
            .connection
            .query_row("SELECT count(*) FROM tool_outputs", [], |row| row.get(0))
            .unwrap();
        let event_table: Option<String> = database
            .connection
            .query_row(
                "SELECT name FROM sqlite_schema WHERE type = 'table' AND name = 'event'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(session_rows, 1);
        assert_eq!(history_rows, 1);
        assert_eq!(output_rows, 1);
        assert!(event_table.is_none());
    }

    #[test]
    fn stale_session_writer_is_rejected() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("base".into()));
        let cursor = database.save(&session, None).unwrap();
        session.set_persisted_write_version(Some(cursor.write_version()));
        let mut first = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        let mut second = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        first.set_title("first".into());
        second.set_title("second".into());

        database.save(&first, None).unwrap();
        let error = database.save(&second, None).unwrap_err();

        assert!(matches!(
            error,
            SessionError::ConcurrentSessionWriter { .. }
        ));
        assert_eq!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap()
                .title,
            "first"
        );
    }

    #[test]
    fn newer_cursor_cannot_authenticate_an_older_snapshot() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("base".into()));
        let first_cursor = database.save(&session, None).unwrap();
        let mut current = session.clone();
        let mut stale = session.clone();
        current.set_title("current".into());
        let current_cursor = database.save(&current, Some(&first_cursor)).unwrap();
        stale.set_title("stale".into());

        assert!(matches!(
            database.save(&stale, Some(&current_cursor)),
            Err(SessionError::ConcurrentSessionWriter { .. })
        ));
        assert_eq!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap()
                .title,
            "current"
        );
    }

    #[test]
    fn state_dir_apis_ignore_jsonl_sessions() {
        let (_temp, state_dir) = state_dir();
        let sessions_dir = state_dir.ensure_subdir(super::super::SESSIONS_DIR).unwrap();
        let id = SessionId::generate();
        let source = sessions_dir.join(format!("{id}.jsonl"));
        fs::write(
            &source,
            format!(
                "{}\n{}\n",
                json!({
                    "t": "header",
                    "v": super::super::LOG_FORMAT_VERSION,
                    "id": id,
                    "model": MODEL,
                    "cwd": CWD,
                    "created_at": 0,
                }),
                json!({"t": "msg", "d": TestMessage("legacy".into())}),
            ),
        )
        .unwrap();

        assert!(matches!(
            TestSession::load(id, &state_dir),
            Err(SessionError::Storage(StorageError::NotFound(_)))
        ));
        assert!(TestSession::list(CWD, &state_dir).unwrap().is_empty());
        assert!(source.exists(), "a stray log is ignored, not consumed");
    }

    #[test]
    fn stale_writer_cannot_recreate_deleted_session() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("base".into()));
        database.save(&session, None).unwrap();
        let mut stale = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        let recreation = database.delete(session.id, Some(0)).unwrap();
        assert!(matches!(
            database.delete(session.id, None),
            Err(SessionError::Storage(StorageError::NotFound(_)))
        ));
        assert_eq!(database.tombstone_version(session.id).unwrap(), Some(0));
        stale.push_message(TestMessage("stale".into()));

        let error = database.save(&stale, None).unwrap_err();

        assert!(matches!(
            error,
            SessionError::Storage(StorageError::NotFound(_))
        ));
        let older_generation = stale.clone();
        let recreated_cursor = database.recreate(&stale, &recreation).unwrap();
        assert_eq!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap()
                .messages()
                .len(),
            2
        );
        assert!(matches!(
            database.save(&older_generation, Some(&recreated_cursor)),
            Err(SessionError::ConcurrentSessionWriter { .. })
        ));
        stale.push_message(TestMessage("new generation".into()));
        database.save(&stale, Some(&recreated_cursor)).unwrap();
    }

    #[test]
    fn stale_shrink_does_not_create_or_prune_archives() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        for message in ["one", "two", "three"] {
            session.push_message(TestMessage(message.into()));
        }
        database.save(&session, None).unwrap();
        let mut current = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        let mut stale = current.clone();
        current.set_title("current".into());
        database.save(&current, None).unwrap();
        stale.truncate_messages(1);

        let error = database.save(&stale, None).unwrap_err();

        assert!(matches!(
            error,
            SessionError::ConcurrentSessionWriter { .. }
        ));
        let archive_dir = state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        assert!(!archive_dir.exists());
    }

    #[test]
    fn failed_shrink_keeps_existing_archive_retention_unchanged() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        for message in ["one", "two", "three"] {
            session.push_message(TestMessage(message.into()));
        }
        database.save(&session, None).unwrap();
        let mut shrinking = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        shrinking.truncate_messages(1);
        let archive_dir = state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        fs::create_dir_all(&archive_dir).unwrap();
        let existing = archive_dir.join("1.jsonl");
        fs::write(&existing, b"existing recovery data").unwrap();
        database
            .connection
            .execute_batch(
                "CREATE TRIGGER reject_history_insert BEFORE INSERT ON main_history_items \
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .unwrap();

        assert!(database.save(&shrinking, None).is_err());

        let archives = super::super::archives_newest_first(&archive_dir);
        assert_eq!(archives.len(), 1);
        assert_eq!(archives[0].path, existing);
        assert_eq!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap()
                .messages()
                .len(),
            3
        );
    }

    #[test]
    fn pending_archive_is_reconciled_from_committed_version() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let mut current = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        current.set_title("version one".into());
        database.save(&current, None).unwrap();
        drop(database);
        let archive_dir = state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        fs::create_dir_all(&archive_dir).unwrap();
        let pending_name = format!(".pending-0-{}.jsonl", SessionId::generate());
        fs::write(archive_dir.join(&pending_name), b"recovery").unwrap();
        let connection = Connection::open(state_dir.path().join(SESSIONS_DB_FILE)).unwrap();
        connection
            .execute(
                "INSERT INTO pending_archives \
                 (session_id, expected_write_version, pending_name, byte_count) \
                 VALUES (?1, 0, ?2, ?3)",
                params![session.id.as_bytes().as_slice(), pending_name, 8],
            )
            .unwrap();
        drop(connection);

        drop(SessionDatabase::open(&state_dir).unwrap());

        assert!(archive_dir.join("1.jsonl").exists());
        assert_eq!(fs::read_dir(archive_dir).unwrap().count(), 1);
    }

    #[test]
    fn pending_archives_finalize_in_generation_order() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let mut current = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        current.set_title("one".into());
        database.save(&current, None).unwrap();
        current = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        current.set_title("two".into());
        database.save(&current, None).unwrap();
        drop(database);
        let archive_dir = state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        fs::create_dir_all(&archive_dir).unwrap();
        let first = format!(".pending-0-{}.jsonl", SessionId::generate());
        let second = format!(".pending-1-{}.jsonl", SessionId::generate());
        fs::write(archive_dir.join(&first), b"first").unwrap();
        fs::write(archive_dir.join(&second), b"second").unwrap();
        let connection = Connection::open(state_dir.path().join(SESSIONS_DB_FILE)).unwrap();
        for (version, name, bytes) in [(1, &second, 6), (0, &first, 5)] {
            connection
                .execute(
                    "INSERT INTO pending_archives \
                     (session_id, expected_write_version, pending_name, byte_count) \
                     VALUES (?1, ?2, ?3, ?4)",
                    params![session.id.as_bytes().as_slice(), version, name, bytes],
                )
                .unwrap();
        }
        drop(connection);

        drop(SessionDatabase::open(&state_dir).unwrap());

        assert_eq!(fs::read(archive_dir.join("1.jsonl")).unwrap(), b"first");
        assert_eq!(fs::read(archive_dir.join("2.jsonl")).unwrap(), b"second");
    }

    #[test]
    fn fresh_unregistered_pending_archive_is_not_raced_by_cleanup() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        drop(database);
        let archive_dir = state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        fs::create_dir_all(&archive_dir).unwrap();
        fs::write(
            archive_dir.join(format!(".pending-0-{}.jsonl", SessionId::generate())),
            b"uncommitted",
        )
        .unwrap();

        drop(SessionDatabase::open(&state_dir).unwrap());

        assert_eq!(fs::read_dir(archive_dir).unwrap().count(), 1);
    }

    #[test]
    fn pending_cleanup_jobs_resume_when_database_reopens() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let paths = seed_artifacts(&state_dir, session.id);
        database.delete(session.id, Some(0)).unwrap();
        drop(database);

        let database = SessionDatabase::open(&state_dir).unwrap();

        assert!(paths.iter().all(|path| !path.exists()));
        let jobs: Vec<String> = database
            .connection
            .prepare("SELECT kind FROM cleanup_jobs")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(jobs, [CHANGE_RECORDS_CLEANUP], "{RELEASE_AWAITS_STORES}");
    }

    #[test]
    fn a_change_records_job_waits_for_the_stores_then_releases_the_session_everywhere() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let other = SessionId::generate().legacy_base58();
        let stores = held_stores(&[session.id.legacy_base58(), other.clone()]);

        database.delete(session.id, Some(0)).unwrap();
        assert_eq!(
            change_records_job(&database, session.id),
            Some(None),
            "{DELETE_QUEUES_RELEASE}"
        );
        database.process_cleanup_jobs().unwrap();
        assert_eq!(
            change_records_job(&database, session.id),
            Some(Some(NO_CHANGE_STORES.to_owned())),
            "{RELEASE_AWAITS_STORES}"
        );

        database.change_stores = Some(stores.clone());
        retry_cleanup_now(&database);
        assert_eq!(database.process_cleanup_jobs().unwrap(), 1);

        assert_eq!(change_records_job(&database, session.id), None);
        for key in CHANGE_STORE_KEYS {
            assert_eq!(stores.store(key).holders, [other.as_str()], "{RELEASED}");
        }
    }

    #[test]
    fn a_refused_release_stays_pending_until_it_succeeds() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let stores = held_stores(&[session.id.legacy_base58()]);
        stores.refusing.store(true, Ordering::SeqCst);
        database.change_stores = Some(stores.clone());
        database.delete(session.id, Some(0)).unwrap();

        database.process_cleanup_jobs().unwrap();

        let error = change_records_job(&database, session.id).flatten().unwrap();
        assert!(error.contains(REFUSED), "{error}");
        stores.refusing.store(false, Ordering::SeqCst);
        retry_cleanup_now(&database);
        assert_eq!(database.process_cleanup_jobs().unwrap(), 1);
        assert_eq!(change_records_job(&database, session.id), None);
        for key in CHANGE_STORE_KEYS {
            assert!(stores.store(key).holders.is_empty(), "{RELEASED}");
        }
    }

    #[test]
    fn a_pending_snapshot_job_is_dropped() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = SessionId::generate();
        database
            .connection
            .execute(
                "INSERT INTO cleanup_jobs (session_id, kind, next_attempt_ms) VALUES (?1, ?2, 0)",
                params![session.as_bytes().as_slice(), LEGACY_SNAPSHOT_CLEANUP],
            )
            .unwrap();

        database.process_cleanup_jobs().unwrap();

        assert_eq!(database.stats().unwrap().pending_cleanup_jobs, 0);
    }

    #[test]
    fn trimming_to_the_transcript_tier_drops_record_coverage() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = session_with_outputs();
        session.meta.record_coverage = Some(RecordCoverage {
            store: RELOCATION_STORE.into(),
            since: None,
        });
        database.save(&session, None).unwrap();
        let before = root_on(&database.connection, session.id).unwrap();
        let lease = SessionLease::acquire(&state_dir, session.id).unwrap();

        let report = database.trim(&lease).unwrap();

        let loaded: TestSession = database.load(session.id).unwrap();
        assert!(
            loaded.meta.record_coverage.is_none(),
            "{TRIM_DROPS_COVERAGE}"
        );
        let after = root_on(&database.connection, session.id).unwrap();
        assert_eq!(
            after.logical_bytes
                + before.metadata.len()
                + usize::try_from(report.tool_output_row_bytes).unwrap(),
            before.logical_bytes + after.metadata.len()
        );
    }

    #[test]
    fn cleanup_failure_does_not_lose_recreation_capability() {
        let (_temp, state_dir) = state_dir();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("base".into()));
        session.save(&state_dir).unwrap();
        let archive_path = state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
        fs::write(&archive_path, b"not a directory").unwrap();

        let recreation =
            TestSession::delete_for_recreation(session.id, &state_dir, Some(0)).unwrap();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.recreate(&session, &recreation).unwrap();

        assert!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .is_ok()
        );
    }

    /// The user moved the session after its writer had read it.
    #[test]
    fn a_session_created_anew_stays_in_the_space_it_was_moved_to() {
        let (_temp, state_dir) = state_dir();
        let mut session = TestSession::new(MODEL, CWD);
        session.space = Some(spaces::GENERAL);
        session.save(&state_dir).unwrap();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let space = database.spaces().made("Client");
        database
            .spaces()
            .move_sessions(&[session.id], space, "test")
            .unwrap();

        let recreation = database.delete(session.id, None).unwrap();
        database.recreate(&session, &recreation).unwrap();

        let stored = database.spaces().session_space(session.id).unwrap();
        assert_eq!(stored, Some(space));
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_never_follows_symlinked_artifact_roots() {
        use std::os::unix::fs::symlink;

        let (_temp, state_dir) = state_dir();
        let mut session = TestSession::new(MODEL, CWD);
        session.save(&state_dir).unwrap();
        let outside = state_dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep"), b"data").unwrap();
        let sessions_dir = state_dir.ensure_subdir(super::super::SESSIONS_DIR).unwrap();
        symlink(&outside, sessions_dir.join(super::super::ARCHIVE_DIR)).unwrap();

        TestSession::delete_for_recreation(session.id, &state_dir, Some(0)).unwrap();

        assert!(outside.join("keep").exists());
    }

    #[cfg(unix)]
    #[test]
    fn archive_creation_rejects_symlinked_roots() {
        use std::os::unix::fs::symlink;

        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("one".into()));
        session.push_message(TestMessage("two".into()));
        database.save(&session, None).unwrap();
        let mut shrinking = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        shrinking.truncate_messages(1);
        let outside = tempfile::tempdir().unwrap();
        let sessions_dir = state_dir.ensure_subdir(super::super::SESSIONS_DIR).unwrap();
        symlink(outside.path(), sessions_dir.join(super::super::ARCHIVE_DIR)).unwrap();

        assert!(database.save(&shrinking, None).is_err());
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn destructive_shrink_exports_bounded_archive() {
        let (_temp, state_dir) = state_dir();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("one".into()));
        session.push_message(TestMessage("two".into()));
        session.save(&state_dir).unwrap();
        session.truncate_messages(1);

        session.save(&state_dir).unwrap();

        let archive_dir = state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(session.id.to_string());
        let archive = fs::read_dir(archive_dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let bytes = fs::read(archive).unwrap();
        assert!(bytes.starts_with(b"{\"t\":\"header\""));
        let database = SessionDatabase::open(&state_dir).unwrap();
        let pending: i64 = database
            .connection
            .query_row("SELECT count(*) FROM pending_archives", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(pending, 0);
    }

    #[test]
    fn new_database_has_incremental_vacuum_and_reports_stats() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        let stats = database.stats().unwrap();

        assert_eq!(stats.auto_vacuum, 2);
        assert_eq!(stats.schema_version, SCHEMA_VERSION);
        assert_eq!(stats.page_size, PAGE_SIZE as u64);
        database.quick_check().unwrap();
    }

    #[test]
    fn change_stores_count_toward_the_state_but_toward_no_session() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        let id = SessionId::generate();
        seed_artifacts(&state_dir, id);
        let session_bytes = database.artifact_bytes(id);
        let store = state_dir
            .path()
            .join(WORKSPACE_CHANGES_DIR)
            .join(CHANGE_STORE_KEYS[0]);
        let legacy =
            LEGACY_SNAPSHOT_DIRS.map(|name| state_dir.path().join(name).join(id.to_string()));
        for directory in iter::once(&store).chain(&legacy) {
            fs::create_dir_all(directory).unwrap();
            fs::write(directory.join(ARTIFACT_NAME), CHANGE_RECORD_DATA).unwrap();
        }

        assert_eq!(
            database.stats().unwrap().snapshot_bytes,
            CHANGE_RECORD_DATA.len() as u64,
            "{STATS_COUNT_CHANGE_STORES}"
        );
        assert_eq!(
            database.artifact_bytes(id),
            session_bytes,
            "{RECORDS_BELONG_TO_NO_SESSION}"
        );
    }

    const LCG_MULTIPLIER: u64 = 6364136223846793005;
    const LCG_INCREMENT: u64 = 1442695040888963407;
    const VACUUM_ROWS: u64 = 64;
    const VACUUM_ROW_BYTES: usize = 8192;

    /// Hex drawn from an LCG, so a stored row still costs pages after
    /// compression. A repeated character would collapse to a few bytes and the
    /// freelist this test measures would never grow.
    fn high_entropy_text(seed: u64, bytes: usize) -> String {
        let mut state = seed | 1;
        let mut text = String::with_capacity(bytes + size_of::<u64>() * 2);
        while text.len() < bytes {
            state = state
                .wrapping_mul(LCG_MULTIPLIER)
                .wrapping_add(LCG_INCREMENT);
            text.push_str(&format!("{state:016x}"));
        }
        text.truncate(bytes);
        text
    }

    #[test]
    fn incremental_vacuum_frees_every_requested_page() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        for index in 0..VACUUM_ROWS {
            session.insert_tool_output(
                format!("output-{index}"),
                json!({"text": high_entropy_text(index, VACUUM_ROW_BYTES)}),
            );
        }
        database.save(&session, None).unwrap();
        database.delete(session.id, None).unwrap();
        let freelist = database.freelist_pages().unwrap();
        assert!(freelist > 1, "deleting rows must leave several free pages");

        let freed = database
            .incremental_vacuum(u32::try_from(freelist).unwrap())
            .unwrap();

        assert_eq!(freed, freelist);
        assert_eq!(database.freelist_pages().unwrap(), 0);
    }

    #[test]
    fn oversized_payload_is_rejected_before_write() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("x".repeat(MAX_PAYLOAD_BYTES)));

        let error = database.save(&session, None).unwrap_err();

        assert!(matches!(error, SessionError::LimitExceeded { .. }));
        assert!(database.persisted_session_ids().unwrap().is_empty());
    }

    #[test]
    fn identifier_and_json_depth_limits_are_enforced() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.set_model("x".repeat(MAX_IDENTIFIER_BYTES + 1));

        assert!(matches!(
            database.save(&session, None),
            Err(SessionError::LimitExceeded { .. })
        ));
        let nested = format!(
            "{}null{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        assert!(matches!(
            validate_json_depth(&nested),
            Err(SessionError::LimitExceeded { .. })
        ));
    }

    /// A session's stored size reads, without loading it, as the
    /// uncompressed figure its load weighs itself against, not the
    /// compressed bytes its rows hold.
    #[test]
    fn logical_bytes_reads_what_a_load_weighs_not_the_compressed_rows() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let message = ARTIFACT_NAME.repeat(COMPRESSIBLE_REPEATS);
        session.push_message(TestMessage(message.clone()));
        database.save(&session, None).unwrap();
        let compressed: i64 = database
            .connection
            .query_row(
                "SELECT sum(length(payload)) FROM main_history_items WHERE session_id = ?1",
                params![session.id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .unwrap();
        let weighed = root_on(&database.connection, session.id)
            .unwrap()
            .logical_bytes;

        let read = database.logical_bytes(session.id).unwrap();

        assert_eq!(read, weighed);
        assert!(read > message.len() && usize::try_from(compressed).unwrap() < message.len());
    }

    #[test]
    fn logical_bytes_of_a_session_never_stored_is_not_found() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        let missing = SessionId::generate();

        let read = database.logical_bytes(missing);

        let not_found = matches!(&read, Err(SessionError::Storage(StorageError::NotFound(id)))
            if *id == missing.to_string());
        assert!(not_found, "{read:?}");
    }

    /// A session only grows through saves, which carry no budget of their own,
    /// so the load ceiling is the one place it can lock a user out. Exercised
    /// through the parameterised path, which leaves the process global alone.
    #[test_case(0, false; "exactly_at_the_ceiling")]
    #[test_case(1, true; "one_byte_over")]
    fn load_refuses_only_above_its_ceiling(slack: usize, refused: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        database.save(&session, None).unwrap();
        let stored = root_on(&database.connection, session.id)
            .unwrap()
            .logical_bytes;

        let loaded =
            load_on::<TestMessage, Value, Value>(&database.connection, session.id, stored - slack);

        match loaded {
            Err(SessionError::LoadBudgetExceeded { maximum, .. }) => {
                assert!(refused, "{CEILING_REFUSED_AT_OR_BELOW}");
                assert_eq!(maximum, stored - slack);
            }
            Ok(_) => assert!(!refused, "{CEILING_ADMITTED_ABOVE}"),
            Err(error) => panic!("{error}"),
        }
    }

    /// The refusal is a dead end unless it says how to get out of it.
    #[test]
    fn load_budget_refusal_names_its_remedies() {
        let id = SessionId::generate();
        let message = SessionError::LoadBudgetExceeded {
            id,
            logical_bytes: DEFAULT_MAX_EAGER_LOAD_BYTES + 1,
            maximum: DEFAULT_MAX_EAGER_LOAD_BYTES,
        }
        .to_string();

        assert!(message.contains(EAGER_LOAD_CONFIG_KEY), "{REMEDY_MISSING}");
        assert!(
            message.contains(&format!("caudra storage trim {id}")),
            "{REMEDY_MISSING}"
        );
    }

    /// The configured ceiling has to reach the public load path, which is the
    /// only consumer of the global.
    #[test]
    fn configured_ceiling_governs_the_public_load() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        database.save(&session, None).unwrap();
        assert_eq!(eager_load_limit(), DEFAULT_MAX_EAGER_LOAD_BYTES);

        set_eager_load_limit(1);
        let refused = database.load::<TestMessage, Value, Value>(session.id);
        set_eager_load_limit(DEFAULT_MAX_EAGER_LOAD_BYTES);

        assert!(
            matches!(refused, Err(SessionError::LoadBudgetExceeded { .. })),
            "{CEILING_ADMITTED_ABOVE}"
        );
        database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn database_and_lock_paths_reject_symlinks() {
        use std::os::unix::fs::symlink;

        for name in [SESSIONS_DB_FILE, SESSIONS_DB_LOCK_FILE] {
            let temp = TempDir::new().unwrap();
            let state_dir = StateDir::from_path(temp.path().join("state"));
            fs::create_dir_all(state_dir.path()).unwrap();
            let outside = temp.path().join("outside");
            fs::write(&outside, b"unchanged").unwrap();
            symlink(&outside, state_dir.path().join(name)).unwrap();

            assert!(SessionDatabase::open(&state_dir).is_err());
            assert_eq!(fs::read(&outside).unwrap(), b"unchanged");
        }
    }

    #[cfg(unix)]
    #[test]
    fn database_and_sidecars_are_owner_only() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        let path = database.path();

        for path in [
            path.clone(),
            database_sidecar(&path, "-wal"),
            database_sidecar(&path, "-shm"),
        ] {
            let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, OWNER_FILE_MODE);
        }
    }

    #[cfg(unix)]
    #[test]
    fn permissive_database_file_is_rejected() {
        let (_temp, state_dir) = state_dir();
        fs::create_dir_all(state_dir.path()).unwrap();
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        fs::write(&path, []).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        assert!(SessionDatabase::open(&state_dir).is_err());
    }

    /// Every file in `state_dir` with its bytes, the database lock with its length alone: on
    /// Windows a lock held on it bars reading it.
    fn database_file_snapshot(state_dir: &StateDir) -> HashMap<PathBuf, Vec<u8>> {
        fs::read_dir(state_dir.path())
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let bytes = match path.ends_with(SESSIONS_DB_LOCK_FILE) {
                    true => fs::metadata(&path).unwrap().len().to_le_bytes().to_vec(),
                    false => fs::read(&path).unwrap(),
                };
                (path, bytes)
            })
            .collect()
    }

    fn assert_read_only_unavailable(result: Result<SessionDatabase, SessionError>) {
        assert!(
            matches!(result, Err(SessionError::Storage(StorageError::Io(error)))
            if error.kind() == io::ErrorKind::WouldBlock
                && error.to_string() == READ_ONLY_DATABASE_UNAVAILABLE)
        );
    }

    #[test_case(true; "enable")]
    #[test_case(false; "disable")]
    fn wal_retention_refuses_unsupported_file_control(persistent: bool) {
        let connection = Connection::open_in_memory().unwrap();
        assert!(matches!(configure_wal_retention(&connection, persistent),
            Err(SessionError::Sqlite(SqliteError::SqliteFailure(error, Some(message))))
                if error.extended_code == ffi::SQLITE_NOTFOUND
                    && message == WAL_PERSISTENCE_CONFIGURATION_FAILED));
    }

    #[cfg(unix)]
    #[test_case(SessionDatabase::open, true; "normal_writer")]
    #[test_case(SessionDatabase::open_state, true; "state_writer")]
    #[test_case(SessionDatabase::open_permission_admin, false; "permission_admin")]
    fn last_writer_close_preserves_sidecars_for_late_read_only_open(
        open: fn(&StateDir) -> Result<SessionDatabase, SessionError>,
        shared_reader_lock: bool,
    ) {
        let (_temp, state_dir) = state_dir();
        if !shared_reader_lock {
            drop(SessionDatabase::open_state(&state_dir).unwrap());
        }
        let mut database = open(&state_dir).unwrap();
        assert_eq!(
            pragma_u64(&database.connection, "journal_size_limit").unwrap(),
            WAL_RETENTION_LIMIT_BYTES
        );
        database.checkpoint(true).unwrap();
        let path = database.path();
        let checkpointed = fs::read(&path).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), checkpointed);
        let wal = database_sidecar(&path, "-wal");
        let shm = database_sidecar(&path, "-shm");
        assert!(fs::metadata(&wal).unwrap().len() > 0);
        let reader_lock = shared_reader_lock.then(|| {
            shared_existing_state_lock(&state_dir.path().join(SESSIONS_DB_LOCK_FILE)).unwrap()
        });
        assert_eq!(database_sidecars_exist(&path).unwrap(), [true, true, false]);
        let identities = || {
            [&path, &wal, &shm].map(|path| {
                let metadata = fs::metadata(path).unwrap();
                (metadata.dev(), metadata.ino())
            })
        };
        let checked_identities = identities();

        drop(database);
        assert_eq!(identities(), checked_identities);
        assert_eq!(fs::metadata(&wal).unwrap().len(), 0);
        let before = database_file_snapshot(&state_dir);
        let read_only = SessionDatabase::open_read_only_nonblocking(&state_dir).unwrap();
        assert_eq!(read_only.latest_id(CWD, None).unwrap(), Some(session.id));
        drop(read_only);

        let after = database_file_snapshot(&state_dir);
        assert_eq!(
            after.keys().collect::<HashSet<_>>(),
            before.keys().collect::<HashSet<_>>()
        );
        assert_eq!(identities(), checked_identities);
        for path in [&path, &wal] {
            assert_eq!(after[path], before[path]);
        }
        drop(reader_lock);
    }

    #[cfg(target_os = "linux")]
    fn posix_locks(paths: &[PathBuf]) -> Vec<String> {
        let pid = process::id().to_string();
        let paths: Vec<PathBuf> = paths
            .iter()
            .map(|path| fs::canonicalize(path).unwrap())
            .collect();
        let descriptors: Vec<String> = fs::read_dir(PROC_FD)
            .unwrap()
            .filter_map(|entry| {
                let entry = entry.unwrap();
                let path = fs::read_link(entry.path()).ok()?;
                paths.contains(&path).then(|| {
                    fs::read_to_string(Path::new(PROC_FDINFO).join(entry.file_name())).unwrap()
                })
            })
            .collect();
        let mut locks: Vec<String> = descriptors
            .iter()
            .flat_map(|descriptor| descriptor.lines())
            .filter_map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                let ["lock:", _, POSIX_LOCK, _, kind, owner, file, start, end] = fields.as_slice()
                else {
                    return None;
                };
                let inode = file.rsplit(':').next()?;
                (*owner == pid).then(|| format!("{inode} {kind} {start} {end}"))
            })
            .collect();
        locks.sort();
        locks.dedup();
        locks
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn posix_lock_observation_resolves_aliases() {
        let (temp, state_dir) = state_dir();
        let live = SessionDatabase::open_state(&state_dir).unwrap();
        live.latest_id(CWD, None).unwrap();
        let alias = temp.path().join(LOCK_PATH_ALIAS);
        symlink(live.path(), &alias).unwrap();

        let held = posix_locks(&[live.path()]);
        assert_eq!(held.len(), 1);
        assert_eq!(posix_locks(&[alias]), held);
    }

    #[cfg(target_os = "linux")]
    #[test_case(""; "database")]
    #[test_case(SHM_SUFFIX; "shared_memory")]
    fn posix_lock_observation_detects_descriptor_close(suffix: &str) {
        let (_temp, state_dir) = state_dir();
        let live = SessionDatabase::open_state(&state_dir).unwrap();
        live.latest_id(CWD, None).unwrap();
        let path = database_sidecar(&live.path(), suffix);
        let files = [path.clone()];
        assert_eq!(posix_locks(&files).len(), 1);

        drop(File::open(path).unwrap());

        assert!(posix_locks(&files).is_empty());
    }

    /// Takes the WAL checkpoint lock the way another process's checkpoint
    /// holds it. An OFD lock conflicts with SQLite's own POSIX locks even in
    /// this process. Dropping the file releases it.
    #[cfg(target_os = "linux")]
    fn hold_checkpoint_lock(database: &Path) -> File {
        let shm = File::options()
            .read(true)
            .write(true)
            .open(database_sidecar(database, SHM_SUFFIX))
            .unwrap();
        // SAFETY: `flock` is plain old data, so all zeroes is a valid value.
        let mut lock: libc::flock = unsafe { mem::zeroed() };
        lock.l_type = libc::F_WRLCK as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        lock.l_start = WAL_CHECKPOINT_LOCK_BYTE;
        lock.l_len = 1;
        // SAFETY: the descriptor is open for the call and `lock` outlives it.
        let status = unsafe { libc::fcntl(shm.as_raw_fd(), libc::F_OFD_SETLK, &lock) };
        assert_eq!(status, 0, "{}", io::Error::last_os_error());
        shm
    }

    #[cfg(target_os = "linux")]
    #[test_case(false; "passive")]
    #[test_case(true; "truncate")]
    fn checkpoint_reports_busy_while_another_connection_checkpoints(truncate: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open_state(&state_dir).unwrap();
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();

        let held = hold_checkpoint_lock(&database.path());
        assert_eq!(
            database.checkpoint(truncate).unwrap(),
            CheckpointResult {
                busy: true,
                frames: None,
            }
        );

        drop(held);
        let released = database.checkpoint(truncate).unwrap();
        assert!(!released.busy);
        assert!(released.frames.is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn opening_another_connection_keeps_the_locks_of_live_ones() {
        let (_temp, state_dir) = state_dir();
        let live = SessionDatabase::open_state(&state_dir).unwrap();
        // A read maps and locks the WAL index, as it is in any working session.
        live.latest_id(CWD, None).unwrap();
        let path = live.path();
        let files = [path.clone(), database_sidecar(&path, SHM_SUFFIX)];
        let held = posix_locks(&files);
        assert_eq!(held.len(), files.len());

        let existing = SessionDatabase::open_existing_state(&state_dir)
            .unwrap()
            .unwrap();
        let fresh = SessionDatabase::open_state(&state_dir).unwrap();

        assert_eq!(posix_locks(&files), held);
        drop((existing, fresh, live));
    }

    #[test]
    fn migration_required_leaves_absent_state_absent() {
        let (_temp, state) = state_dir();
        let missing = StateDir::from_path(state.path().join(SESSIONS_DB_FILE));
        assert!(!SessionDatabase::migration_required(&missing).unwrap());
        assert!(!SessionDatabase::migration_required(&state).unwrap());
        assert!(database_file_snapshot(&state).is_empty());
    }

    #[test_case(SCHEMA_VERSION, false; "current")]
    #[test_case(AGENT_HOLDER_VERSION, true; "older")]
    fn migration_required_leaves_a_closed_database_untouched(version: i64, required: bool) {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open(&state).unwrap();
        configure_wal_retention(&database.connection, false).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(database);
        let before = database_file_snapshot(&state);

        assert_eq!(
            SessionDatabase::migration_required(&state).unwrap(),
            required
        );
        assert_eq!(database_file_snapshot(&state), before);
    }

    #[test_case(OLDER_SCHEMA_VERSION; "negative")]
    #[test_case(NEWER_SCHEMA_VERSION; "newer")]
    fn migration_required_rejects_incompatible_versions_in_the_wal(version: i64) {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open(&state).unwrap();
        database.checkpoint(true).unwrap();
        let checkpointed = fs::read(database.path()).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", version)
            .unwrap();

        assert!(matches!(
            SessionDatabase::migration_required(&state),
            Err(SessionError::UnsupportedSchemaVersion {
                found,
                supported: SCHEMA_VERSION,
            }) if found == version
        ));
        assert_eq!(fs::read(database.path()).unwrap(), checkpointed);
    }

    #[test]
    fn migration_required_sees_pending_prefixed_ids_without_finishing_them() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open(&state).unwrap();
        assert!(!SessionDatabase::migration_required(&state).unwrap());
        database.checkpoint(true).unwrap();
        let path = database.path();
        let checkpointed = fs::read(&path).unwrap();
        database
            .global_state_set(prefixed_ids::PENDING_KEY, &true)
            .unwrap();
        let wal = database_sidecar(&path, "-wal");
        let before = fs::read(&wal).unwrap();

        assert!(SessionDatabase::migration_required(&state).unwrap());
        assert_eq!(fs::read(path).unwrap(), checkpointed);
        assert_eq!(fs::read(wal).unwrap(), before);
    }

    /// Windows cannot unlink a sidecar SQLite holds open, so it never goes missing there.
    #[cfg(unix)]
    #[test_case("-wal", false; "blocking_missing_wal")]
    #[test_case("-shm", false; "blocking_missing_shm")]
    #[test_case("-wal", true; "nonblocking_missing_wal")]
    #[test_case("-shm", true; "nonblocking_missing_shm")]
    fn read_only_open_never_creates_missing_wal_sidecars(suffix: &str, nonblocking: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        let path = database.path();
        fs::remove_file(database_sidecar(&path, suffix)).unwrap();
        let before = database_file_snapshot(&state_dir);

        assert!(SessionDatabase::migration_required(&state_dir).is_err());
        let result = SessionDatabase::open_read_only_inner(
            &state_dir,
            nonblocking.then_some(Duration::ZERO),
            true,
        );
        assert_eq!(database_file_snapshot(&state_dir), before);
        assert_read_only_unavailable(result);
    }

    #[test_case("WAL", false; "blocking_clean_wal")]
    #[test_case("WAL", true; "nonblocking_clean_wal")]
    #[test_case("DELETE", false; "blocking_clean_rollback")]
    #[test_case("DELETE", true; "nonblocking_clean_rollback")]
    fn read_only_open_never_creates_files_for_closed_databases(mode: &str, nonblocking: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        configure_wal_retention(&database.connection, false).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .pragma_update(None, "journal_mode", mode)
            .unwrap();
        let path = database.path();
        drop(database);
        for suffix in DATABASE_SIDECAR_SUFFIXES {
            assert!(!database_sidecar(&path, suffix).exists());
        }
        let before = database_file_snapshot(&state_dir);

        let read_only = SessionDatabase::open_read_only_inner(
            &state_dir,
            nonblocking.then_some(Duration::ZERO),
            true,
        )
        .unwrap();
        assert_eq!(read_only.latest_id(CWD, None).unwrap(), Some(session.id));
        assert_eq!(database_file_snapshot(&state_dir), before);
        drop(read_only);
        assert_eq!(database_file_snapshot(&state_dir), before);
    }

    #[test_case(false; "blocking")]
    #[test_case(true; "nonblocking")]
    fn read_only_open_preserves_uncheckpointed_wal_reads(nonblocking: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.checkpoint(true).unwrap();
        let path = database.path();
        let checkpointed = fs::read(&path).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), checkpointed);
        let before = database_file_snapshot(&state_dir);

        let read_only = SessionDatabase::open_read_only_inner(
            &state_dir,
            nonblocking.then_some(Duration::ZERO),
            true,
        )
        .unwrap();
        assert_eq!(read_only.latest_id(CWD, None).unwrap(), Some(session.id));
        drop(read_only);

        let after = database_file_snapshot(&state_dir);
        assert_eq!(
            after.keys().collect::<HashSet<_>>(),
            before.keys().collect::<HashSet<_>>()
        );
        for path in [&path, &database_sidecar(&path, "-wal")] {
            assert_eq!(after[path], before[path]);
        }
    }

    #[test_case(false; "blocking")]
    #[test_case(true; "nonblocking")]
    fn read_only_offline_open_refuses_live_writer_without_sidecars(nonblocking: bool) {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        configure_wal_retention(&database.connection, false).unwrap();
        database
            .connection
            .pragma_update(None, "journal_mode", "DELETE")
            .unwrap();
        assert_eq!(
            database_sidecars_exist(&database.path()).unwrap(),
            [false, false, false]
        );
        let before = database_file_snapshot(&state_dir);

        assert_read_only_unavailable(SessionDatabase::open_read_only_inner(
            &state_dir,
            nonblocking.then_some(Duration::ZERO),
            true,
        ));
        assert_eq!(database_file_snapshot(&state_dir), before);
    }

    #[test_case(false; "blocking")]
    #[test_case(true; "nonblocking")]
    fn read_only_offline_open_holds_exclusive_lock_until_connection_closes(nonblocking: bool) {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        configure_wal_retention(&database.connection, false).unwrap();
        drop(database);
        let before = database_file_snapshot(&state_dir);
        let read_only = SessionDatabase::open_read_only_inner(
            &state_dir,
            nonblocking.then_some(Duration::ZERO),
            true,
        )
        .unwrap();
        let contender = existing_state_lock(&state_dir.path().join(SESSIONS_DB_LOCK_FILE)).unwrap();

        assert!(matches!(
            contender.try_lock_shared(),
            Err(TryLockError::WouldBlock)
        ));
        assert!(matches!(
            contender.try_lock(),
            Err(TryLockError::WouldBlock)
        ));
        assert_read_only_unavailable(SessionDatabase::open_read_only_inner(
            &state_dir,
            nonblocking.then_some(Duration::ZERO),
            true,
        ));
        assert!(matches!(SessionDatabase::open_permission_admin(&state_dir),
            Err(SessionError::Storage(StorageError::Io(error)))
                if error.kind() == io::ErrorKind::WouldBlock));
        assert_eq!(database_file_snapshot(&state_dir), before);

        drop(read_only);
        contender.try_lock_shared().unwrap();
        drop(contender);
        let mut writable = SessionDatabase::open_state(&state_dir).unwrap();
        writable.save(&TestSession::new(MODEL, CWD), None).unwrap();
    }

    #[test_case(false; "blocking")]
    #[test_case(true; "nonblocking")]
    fn read_only_offline_open_never_ignores_rollback_journal(nonblocking: bool) {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        configure_wal_retention(&database.connection, false).unwrap();
        let path = database.path();
        drop(database);
        fs::write(database_sidecar(&path, "-journal"), UNRECOVERED_JOURNAL).unwrap();
        let before = database_file_snapshot(&state_dir);

        assert_read_only_unavailable(SessionDatabase::open_read_only_inner(
            &state_dir,
            nonblocking.then_some(Duration::ZERO),
            true,
        ));
        assert_eq!(database_file_snapshot(&state_dir), before);
    }

    #[cfg(unix)]
    #[test_case(false, false; "blocking_uri_metacharacters")]
    #[test_case(false, true; "blocking_non_utf8")]
    #[test_case(true, false; "nonblocking_uri_metacharacters")]
    #[test_case(true, true; "nonblocking_non_utf8")]
    fn read_only_offline_uri_preserves_path_bytes(nonblocking: bool, non_utf8: bool) {
        let temp = TempDir::new().unwrap();
        let mut name = URI_PATH_COMPONENT.as_bytes().to_vec();
        if non_utf8 {
            name.push(NON_UTF8_PATH_BYTE);
        }
        let state_dir = StateDir::from_path(temp.path().join(OsString::from_vec(name)));
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        configure_wal_retention(&database.connection, false).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        drop(database);
        let before = database_file_snapshot(&state_dir);

        let read_only = SessionDatabase::open_read_only_inner(
            &state_dir,
            nonblocking.then_some(Duration::ZERO),
            true,
        )
        .unwrap();
        assert_eq!(read_only.latest_id(CWD, None).unwrap(), Some(session.id));
        assert_eq!(database_file_snapshot(&state_dir), before);
        drop(read_only);
        assert_eq!(database_file_snapshot(&state_dir), before);
    }

    fn artifact_paths(state_dir: &StateDir, id: SessionId) -> [PathBuf; 1] {
        [state_dir
            .path()
            .join(super::super::SESSIONS_DIR)
            .join(super::super::ARCHIVE_DIR)
            .join(id.to_string())]
    }

    fn seed_artifacts(state_dir: &StateDir, id: SessionId) -> [PathBuf; 1] {
        let paths = artifact_paths(state_dir, id);
        for path in &paths {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join(ARTIFACT_NAME), b"data").unwrap();
        }
        paths
    }

    /// Every store in [`CHANGE_STORE_KEYS`], each held by `holders`.
    fn held_stores(holders: &[String]) -> Arc<FakeStores> {
        Arc::new(FakeStores::with(CHANGE_STORE_KEYS.map(|key| {
            let store = FakeStore {
                holders: holders.to_vec(),
                ..FakeStore::default()
            };
            (key, store)
        })))
    }

    /// The `change_records` job of `id` and its last error, if it is queued.
    fn change_records_job(database: &SessionDatabase, id: SessionId) -> Option<Option<String>> {
        database
            .connection
            .query_row(
                "SELECT last_error FROM cleanup_jobs WHERE session_id = ?1 AND kind = ?2",
                params![id.as_bytes().as_slice(), CHANGE_RECORDS_CLEANUP],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    fn retry_cleanup_now(database: &SessionDatabase) {
        database
            .connection
            .execute("UPDATE cleanup_jobs SET next_attempt_ms = 0", [])
            .unwrap();
    }

    fn session_with_outputs() -> TestSession {
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage("prompt".into()));
        session.insert_tool_output(
            LARGE_OUTPUT_ID.into(),
            json!({"text": "x".repeat(usize::try_from(TRIM_KEEP_OUTPUT_BYTES).unwrap())}),
        );
        session.insert_tool_output(SMALL_OUTPUT_ID.into(), json!({"todo": []}));
        session
    }

    #[test]
    fn a_fresh_database_gets_the_current_schema_without_migrating() {
        let (_temp, state_dir) = state_dir();
        let database = SessionDatabase::open(&state_dir).unwrap();
        let table_exists = |name| {
            database
                .connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
                    params![name],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap()
        };

        assert_eq!(database.stats().unwrap().schema_version, SCHEMA_VERSION);
        let application_id: i64 = database
            .connection
            .pragma_query_value(None, "application_id", |row| row.get(0))
            .unwrap();
        assert_eq!(application_id, APPLICATION_ID);
        assert!(table_exists(TOMBSTONES_TABLE));
        assert!(table_exists(LEDGER_TABLE), "{FRESH_IS_CURRENT}");
    }

    #[test]
    fn concurrent_initializers_share_the_complete_schema() {
        let (_temp, state_dir) = state_dir();
        let barrier = Arc::new(Barrier::new(INITIALIZER_COUNT + 1));
        let handles = (0..INITIALIZER_COUNT)
            .map(|_| {
                let state_dir = state_dir.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    SessionDatabase::open(&state_dir)?.stats()
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();

        for handle in handles {
            let stats = handle.join().unwrap().unwrap();
            assert_eq!(stats.schema_version, SCHEMA_VERSION);
            assert_eq!(stats.auto_vacuum, INCREMENTAL_AUTO_VACUUM);
        }
    }

    const ADD_SPACE_COLUMN: &str = "ALTER TABLE sessions ADD COLUMN space_id TEXT;";
    const DROP_SPACE_COLUMN: &str = "ALTER TABLE sessions DROP COLUMN space_id;";
    const LEND_USES: &str = "CREATE TABLE session_uses (session_id, kind, item, blocked_by);";
    const DROP_USES: &str = "DROP TABLE session_uses;";

    /// Runs `write`, which uses today's code, on a database from before spaces,
    /// lending it the column for the write only.
    fn write_below_spaces(connection: &Connection, write: impl FnOnce(&Transaction<'_>)) {
        let transaction = connection.unchecked_transaction().unwrap();
        transaction.execute_batch(ADD_SPACE_COLUMN).unwrap();
        write(&transaction);
        transaction.execute_batch(DROP_SPACE_COLUMN).unwrap();
        transaction.commit().unwrap();
    }

    fn insert_root_below_spaces(connection: &Connection, session: &TestSession) {
        let state_dir = StateDir::from_path(PathBuf::new());
        let serialized = SerializedSession::new(session).unwrap();
        write_below_spaces(connection, |transaction| {
            insert_root(transaction, &state_dir, session, None, &serialized).unwrap();
        });
    }

    /// Every save writes the purpose table, so a save with today's code into a
    /// database downgraded below it needs the table for the write and must
    /// drop it again, or the upgrade under test finds it already there.
    fn save_below_purpose_usage(database: &mut SessionDatabase, session: &TestSession) {
        database
            .connection
            .execute_batch(SESSION_PURPOSE_USAGE_TABLE)
            .unwrap();
        database
            .connection
            .execute_batch(USAGE_NO_COST_ESTIMATE_COLUMNS)
            .unwrap();
        database
            .connection
            .execute_batch(CALL_AND_TURN_RECORDS)
            .unwrap();
        database.connection.execute_batch(TURN_INVOCATIONS).unwrap();
        database
            .connection
            .execute_batch(projections::COLUMNS)
            .unwrap();
        database.connection.execute_batch(ADD_SPACE_COLUMN).unwrap();
        database.connection.execute_batch(LEND_USES).unwrap();
        database.save(session, None).unwrap();
        database.connection.execute_batch(DROP_USES).unwrap();
        database
            .connection
            .execute_batch(DROP_SPACE_COLUMN)
            .unwrap();
        database
            .connection
            .execute_batch(session_projections_downgrade!())
            .unwrap();
        database
            .connection
            .execute_batch(tool_call_record_downgrade!())
            .unwrap();
        database
            .connection
            .execute_batch(usage_no_cost_estimate_downgrade!())
            .unwrap();
        database
            .connection
            .execute_batch(PURPOSE_USAGE_DOWNGRADE)
            .unwrap();
    }

    fn seed_schema_eighteen_wal(state: &StateDir) -> SessionId {
        let (_source_temp, source) = state_dir();
        let mut database = SessionDatabase::open_state(&source).unwrap();
        database
            .connection
            .execute_batch(SHARED_REPOSITORIES_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", SHARED_REPOSITORIES_PREVIOUS_SCHEMA)
            .unwrap();
        database.checkpoint(true).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        save_below_purpose_usage(&mut database, &session);
        for suffix in ["", WAL_SUFFIX, SHM_SUFFIX] {
            fs::copy(
                database_sidecar(&database.path(), suffix),
                database_sidecar(&state.path().join(SESSIONS_DB_FILE), suffix),
            )
            .unwrap();
        }
        assert!(
            fs::metadata(database_sidecar(
                &state.path().join(SESSIONS_DB_FILE),
                WAL_SUFFIX
            ))
            .unwrap()
            .len()
                > 0
        );
        session.id
    }

    #[test_case(false; "fresh")]
    #[test_case(true; "schema_eighteen_upgrade_with_wal")]
    fn shared_repositories_start_empty_with_the_current_schema(upgrade: bool) {
        let (_temp, state) = state_dir();
        let id = upgrade.then(|| seed_schema_eighteen_wal(&state));
        let database = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(database.stats().unwrap().schema_version, SCHEMA_VERSION);
        for table in [
            "messages",
            "deliveries",
            "cursors",
            "decisions",
            "work_groups WHERE internal = 0",
            "group_work",
            "work_attempts",
        ] {
            let count: i64 = database
                .connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0);
        }
        if let Some(id) = id {
            let loaded: TestSession = database.load(id).unwrap();
            assert_eq!(loaded.messages(), &[TestMessage(ARTIFACT_NAME.into())]);
            assert!(
                state
                    .path()
                    .join(BACKUPS_DIR)
                    .join(format!(
                        "{SESSIONS_DB_FILE}.v{SHARED_REPOSITORIES_PREVIOUS_SCHEMA}.bak"
                    ))
                    .is_file()
            );
        }
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&database),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn consumer_groups_migrate_from_schema_nineteen_keeping_messages() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(CONSUMER_GROUPS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO messages (sender_route, message_id, kind, topic, sender_session,
                    sender_name, sender_mode, sender_permission, external, text, created_ms)
                 VALUES ('route', 'id', 'topic', 'ci.failures', 'session', 'name', 'build',
                    'ask', 0, 'text', 1)",
                [],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", CONSUMER_GROUPS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: i64 = migrated
            .connection
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(kept, 1);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn automations_migrate_from_schema_twenty_keeping_sessions() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(AUTOMATIONS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", AUTOMATIONS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        assert!(migrated.load_hook_bindings(session.id).unwrap().is_empty());
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn automation_messaging_migrates_from_schema_twenty_one_stamping_existing_work() {
        const EXISTING_STAMPS: [i64; 2] = [1, 2];
        const NEXT_STAMP: i64 = 3;
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(AUTOMATION_MESSAGING_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute_batch(
                "INSERT INTO messages (sender_route, message_id, kind, topic, sender_session,
                    sender_name, sender_mode, sender_permission, external, text, created_ms)
                 VALUES ('route', 'id', 'topic', 'ci.failures', 'session', 'name', 'build',
                    'ask', 0, 'text', 1);
                 INSERT INTO work_groups (name, patterns, concurrency, max_attempts, max_backlog,
                    paused, created_ms, updated_ms)
                 VALUES ('deploy', '[\"ci.*\"]', 1, 3, 10, 0, 1, 1),
                    ('triage', '[\"ci.*\"]', 1, 3, 10, 0, 1, 1);
                 INSERT INTO group_work (group_id, seq, name, state, attempts, available_ms,
                    created_ms, updated_ms)
                 SELECT id, 1, name || '-work', 'pending', 0, 1, 1, 1 FROM work_groups ORDER BY id;",
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", AUTOMATION_MESSAGING_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let stamps = || -> Vec<i64> {
            let mut statement = migrated
                .connection
                .prepare("SELECT changed FROM group_work ORDER BY id")
                .unwrap();
            statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(stamps(), EXISTING_STAMPS);
        migrated
            .connection
            .execute("UPDATE group_work SET state = 'cancelled' WHERE id = 1", [])
            .unwrap();
        assert_eq!(stamps(), [NEXT_STAMP, EXISTING_STAMPS[1]]);
        let automation: Option<String> = migrated
            .connection
            .query_row("SELECT sender_automation FROM messages", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(automation, None);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn memory_journal_migrates_from_schema_twenty_two_keeping_sessions() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(MEMORY_JOURNAL_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", MEMORY_JOURNAL_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn autopilot_decisions_migrate_from_schema_twenty_three_keeping_sessions() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(AUTOPILOT_DECISIONS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", AUTOPILOT_DECISIONS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn engine_decisions_migrate_from_schema_twenty_four_keeping_sessions() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        downgrade_autopilot_audit(&database.connection);
        database
            .connection
            .execute_batch(ENGINE_DECISIONS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", ENGINE_DECISIONS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        assert!(
            migrated
                .load_engine_decisions(session.id)
                .unwrap()
                .is_empty()
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn engine_decisions_from_schema_thirty_nine_load_without_a_screening() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(SCREENING_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO engine_decisions (session_id, seq, at, feature, mode, outcome, \
                 summary, details, tool_use_id) \
                 VALUES (?1, 1, 0, 'content_screening', 'enforce', 'acted', '', '[]', 'call')",
                [session.id.as_bytes().as_slice()],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", SCREENING_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        let rows = migrated.load_engine_decisions(session.id).unwrap();
        assert_eq!(rows.len(), 1, "{MIGRATION_KEEPS_DECISIONS}");
        assert_eq!(rows[0].screening, None);
    }

    #[test]
    fn session_usage_past_u32_survives_a_reload() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let turn = StoredTokenUsage {
            cache_read: u64::from(u32::MAX),
            ..StoredTokenUsage::default()
        };
        session.add_model_usage(MODEL, LedgerPurpose::Chat, turn);
        session.add_model_usage(MODEL, LedgerPurpose::Chat, turn);
        database.save(&session, None).unwrap();

        let kept: TestSession = database.load(session.id).unwrap();

        assert_eq!(
            kept.usage_by_model()[MODEL].cache_read,
            2 * u64::from(u32::MAX)
        );
        assert_eq!(
            kept.usage_by_purpose()[LedgerPurpose::Chat.storage_name()],
            session.usage_by_purpose()[LedgerPurpose::Chat.storage_name()]
        );
    }

    #[test]
    fn purpose_usage_migrates_from_schema_twenty_five_keeping_sessions() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.add_model_usage(MODEL, LedgerPurpose::Chat, PURPOSE_TURN);
        database.save(&session, None).unwrap();
        downgrade_autopilot_audit(&database.connection);
        database
            .connection
            .execute_batch(PURPOSE_USAGE_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", PURPOSE_USAGE_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let mut migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let mut kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.usage_by_model()[MODEL], PURPOSE_TURN);
        assert!(kept.usage_by_purpose().is_empty());
        kept.add_model_usage(MODEL, LedgerPurpose::Goal, PURPOSE_TURN);
        migrated.save(&kept, None).unwrap();
        let reloaded: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(
            reloaded.usage_by_purpose()[LedgerPurpose::Goal.storage_name()],
            PURPOSE_TURN
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    /// Puts autopilot's log back as schema 26 left it: decisions without what
    /// they said or came to, and no engagements.
    fn downgrade_autopilot_audit(connection: &Connection) {
        connection.execute_batch(AUTOPILOT_AUDIT_DOWNGRADE).unwrap();
        connection.execute_batch(DECISIONS_TABLE_V24).unwrap();
    }

    #[test]
    fn autopilot_audit_migrates_from_schema_twenty_six_keeping_decisions() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let decision = StoredAutopilotDecision {
            seq: AUDIT_SEQ,
            at_ms: HISTORY_TIME_MS,
            kind: AUDIT_KIND.into(),
            action: Some(AUDIT_ACTION.into()),
            subject: AUDIT_SUBJECT.into(),
            reason: AUDIT_REASON.into(),
            agent: Some(AUDIT_AGENT.into()),
            tool_use_id: Some(AUDIT_TOOL_USE_ID.into()),
            history_len: AUDIT_HISTORY_LEN,
            model: Some(MODEL.into()),
            usage: Some(PURPOSE_TURN),
            cost: Some(AUDIT_COST),
            engagement: None,
            item: None,
            payload: None,
            outcome: None,
        };
        downgrade_autopilot_audit(&database.connection);
        database
            .connection
            .execute(
                "INSERT INTO autopilot_decisions (session_id, seq, at, kind, action, subject, \
                     reason, agent, tool_use_id, history_len, model, usage, cost) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    session.id.as_bytes().as_slice(),
                    to_i64(decision.seq, "seq").unwrap(),
                    to_i64(decision.at_ms, "at").unwrap(),
                    decision.kind,
                    decision.action,
                    decision.subject,
                    decision.reason,
                    decision.agent,
                    decision.tool_use_id,
                    to_i64(decision.history_len, "history_len").unwrap(),
                    decision.model,
                    serde_json::to_string(&PURPOSE_TURN).unwrap(),
                    decision.cost,
                ],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", AUTOPILOT_AUDIT_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            migrated.load_autopilot_decisions(session.id).unwrap(),
            vec![decision],
            "{MIGRATION_KEEPS_DECISIONS}"
        );
        assert!(
            migrated
                .load_autopilot_engagements(session.id)
                .unwrap()
                .is_empty()
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn goal_log_migrates_from_schema_twenty_seven_keeping_sessions() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(GOAL_LOG_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", GOAL_LOG_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        assert!(migrated.load_goals(session.id).unwrap().is_empty());
        assert!(
            migrated
                .load_goal_evaluations(session.id)
                .unwrap()
                .is_empty()
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn history_search_migrates_from_schema_twenty_eight_keeping_sessions() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(HISTORY_SEARCH_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", HISTORY_SEARCH_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        let indexed: i64 = migrated
            .connection
            .query_row("SELECT count(*) FROM history_search_docs", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(indexed, 0);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn source_code_rename_migrates_every_stored_name_from_schema_twenty_nine() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let id = session.id.as_bytes().to_vec();
        let history = [
            json!({"type": "tool_call", "name": "code_refs", "input": {"symbol": "code_refs"}}),
            json!({"type": "tool_call", "name": "batch", "input": {"tool_calls": [
                {"tool": "code_context", "parameters": {"task": "x"}},
                {"tool": "code_map"},
            ]}}),
            json!({"type": "tool_call", "name": "code_map", "input": {}}),
        ];
        let outputs = [
            (
                "refs",
                json!({"CodeGraph": {"headline": "callers", "rows": []}}),
            ),
            (
                "batch",
                json!({"Batch": {"entries": [
                    {"tool": "code_refs", "output": {"CodeGraph": {"rows": []}}},
                ], "text": ""}}),
            ),
            ("plain", json!({"Plain": {"text": "code_refs"}})),
        ];
        let rules = json!([{
            "rule": {"subject": {"kind": "native", "owner": "workcell", "contract": "code.refs.v1"}},
            "review": {"tool": "code_refs"},
        }, {
            "rule": {"subject": {"kind": "native", "owner": "workcell", "contract": "code.map.v1"}},
            "review": {"tool": "code_map"},
        }]);
        let connection = &database.connection;
        connection
            .execute(
                "INSERT INTO subagent_streams (session_id, subagent_id) VALUES (?1, 'child')",
                params![id],
            )
            .unwrap();
        for (ordinal, item) in history.iter().enumerate() {
            let payload = item.to_string();
            let stored = compress_payload(&payload).unwrap();
            connection
                .execute(
                    "INSERT INTO main_history_items VALUES (?1, ?2, ?3, ?4)",
                    params![id, 100 + ordinal as i64, stored, payload.len() as i64],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO subagent_history_items VALUES (?1, 'child', ?2, ?3, ?4)",
                    params![id, ordinal as i64, stored, payload.len() as i64],
                )
                .unwrap();
        }
        for (tool_id, output) in &outputs {
            let payload = output.to_string();
            connection
                .execute(
                    "INSERT INTO tool_outputs (session_id, tool_id, payload, byte_count) \
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        id,
                        tool_id,
                        compress_payload(&payload).unwrap(),
                        payload.len() as i64
                    ],
                )
                .unwrap();
        }
        for tool in ["code_context", "code_refs", "code_map"] {
            connection
                .execute(
                    "INSERT INTO tool_ledger VALUES (0, ?1, 'builtin', ?2, 'success', 1, 1, 1, x'', ?2, ?2)",
                    params![tool, CWD],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO session_tool_usage VALUES (?1, ?2, 'builtin', 'success', 1, 1, 1, x'')",
                    params![id, tool],
                )
                .unwrap();
        }
        for feature in ["code_context", "goal"] {
            connection
                .execute(
                    "INSERT INTO decisions (ts, feature, question_set_id, question_set_version, \
                     endpoint_kind, model, state, questions, latency_ms, mode, effect, meta) \
                     VALUES (0, ?1, 'set', '1', 'local', ?2, 'answered', '[]', 0, 'shadow', 'none', '{}')",
                    params![feature, MODEL],
                )
                .unwrap();
        }
        connection
            .execute(
                "INSERT INTO engine_decisions (session_id, seq, at, feature, mode, outcome, summary, details, agent, tool_use_id, history_len) \
                 VALUES (?1, 1, 0, 'code_context', 'enforce', 'acted', '', '{}', NULL, 'call', NULL)",
                params![id],
            )
            .unwrap();
        connection
            .execute(
                "INSERT OR REPLACE INTO state VALUES (?1, ?2, ?3, 0)",
                params![STATE_SCOPE_GLOBAL, PERMISSION_RULES_KEY, rules.to_string()],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE sessions SET metadata = json_set(metadata, ?2, json(?3)) WHERE id = ?1",
                params![
                    id,
                    format!("$.{PERMISSION_METADATA_KEY}"),
                    rules.to_string()
                ],
            )
            .unwrap();
        let generation = |connection: &Connection| -> i64 {
            connection
                .query_row("SELECT generation FROM permission_clock", [], |row| {
                    row.get(0)
                })
                .unwrap()
        };
        let retired_before: Vec<u8> = connection
            .query_row(
                "SELECT payload FROM main_history_items WHERE session_id = ?1 AND ordinal = 102",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        let generation_before = generation(connection);
        connection
            .execute(
                "INSERT INTO history_search_docs (session_id, stream, ordinal, item_id, kind, tool, at_ms) \
                 VALUES (?1, '', 100, x'01', 0, 'code_refs', 0)",
                params![id],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO history_search_cursors VALUES (?1, '', 3, NULL, NULL)",
                params![id],
            )
            .unwrap();
        downgrade_provider_accounts(&database.connection);
        database
            .connection
            .pragma_update(None, "user_version", SOURCE_CODE_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let connection = &migrated.connection;
        let payload = |table: &str, key: &str, value: SqlValue| -> Value {
            let (stored, byte_count): (Vec<u8>, i64) = connection
                .query_row(
                    &format!("SELECT payload, byte_count FROM {table} WHERE session_id = ?1 AND {key} = ?2"),
                    params![id, value],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            let text = decompress_payload(&stored, "payload").unwrap();
            assert_eq!(byte_count, text.len() as i64);
            serde_json::from_str(&text).unwrap()
        };
        for (table, first) in [("main_history_items", 100), ("subagent_history_items", 0)] {
            assert_eq!(
                payload(table, "ordinal", SqlValue::Integer(first))["name"],
                "source_code_refs",
                "{MIGRATION_RENAMES_SOURCE_CODE}"
            );
            assert_eq!(
                payload(table, "ordinal", SqlValue::Integer(first + 1))["input"]["tool_calls"],
                json!([
                    {"tool": "source_code_context", "parameters": {"task": "x"}},
                    {"tool": "code_map"},
                ]),
                "{MIGRATION_RENAMES_SOURCE_CODE}"
            );
        }
        let retired_after: Vec<u8> = connection
            .query_row(
                "SELECT payload FROM main_history_items WHERE session_id = ?1 AND ordinal = 102",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(retired_after, retired_before, "{MIGRATION_KEEPS_RETIRED}");
        let history_index_rows: i64 = connection
            .query_row(
                "SELECT (SELECT count(*) FROM history_search_docs) + (SELECT count(*) FROM history_search_cursors)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(history_index_rows, 0, "{MIGRATION_RESETS_HISTORY_INDEX}");
        let output =
            |tool_id: &str| payload("tool_outputs", "tool_id", SqlValue::Text(tool_id.into()));
        assert_eq!(
            output("refs"),
            json!({"SourceCodeGraph": {"headline": "callers", "rows": []}})
        );
        assert_eq!(
            output("batch"),
            json!({"Batch": {"entries": [
                {"tool": "source_code_refs", "output": {"SourceCodeGraph": {"rows": []}}},
            ], "text": ""}})
        );
        assert_eq!(output("plain"), outputs[2].1);
        let names = |sql: &str| -> Vec<String> {
            connection
                .prepare(sql)
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        let expected_tools = ["code_map", "source_code_context", "source_code_refs"];
        assert_eq!(
            names("SELECT tool FROM tool_ledger ORDER BY tool"),
            expected_tools
        );
        assert_eq!(
            names("SELECT tool FROM session_tool_usage ORDER BY tool"),
            expected_tools
        );
        assert_eq!(
            names("SELECT feature FROM decisions ORDER BY feature"),
            ["goal", "source_code_context"]
        );
        assert_eq!(
            names("SELECT feature FROM engine_decisions"),
            ["source_code_context"]
        );
        let renamed_rules = json!([{
            "rule": {"subject": {"kind": "native", "owner": "workcell", "contract": "source_code.refs.v1"}},
            "review": {"tool": "source_code_refs"},
        }, rules[1]]);
        let global: String = connection
            .query_row(
                "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
                params![STATE_SCOPE_GLOBAL, PERMISSION_RULES_KEY],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&global).unwrap(),
            renamed_rules
        );
        let session_rules: String = connection
            .query_row(
                "SELECT metadata -> ?2 FROM sessions WHERE id = ?1",
                params![id, format!("$.{PERMISSION_METADATA_KEY}")],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&session_rules).unwrap(),
            renamed_rules
        );
        assert!(generation(connection) > generation_before);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    /// Puts the provider accounts schema back as schema 30 left it: no health
    /// or switch tables, and a ledger keyed without the account.
    fn downgrade_provider_accounts(connection: &Connection) {
        connection
            .execute_batch(PROVIDER_ACCOUNTS_DOWNGRADE)
            .unwrap();
        connection
            .execute_batch(USAGE_LEDGER_BEFORE_PROVIDER_ACCOUNTS)
            .unwrap();
    }

    #[test]
    fn provider_accounts_migrate_from_schema_thirty_keeping_spend_unattributed() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        downgrade_provider_accounts(&database.connection);
        database
            .connection
            .execute(
                "INSERT INTO usage_ledger VALUES (0, ?1, ?2, ?3, 'chat', 0, 0, 2, 3, 5, 7, ?4, 1, 0)",
                params![LEDGER_PROVIDER, MODEL, CWD, LEDGER_COST],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", PROVIDER_ACCOUNTS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let unattributed = ledger_entry(CWD);
        let kept = migrated.usage_buckets(None).unwrap();
        assert_eq!(kept.len(), 1, "{MIGRATION_KEEPS_UNATTRIBUTED_SPEND}");
        assert_eq!(
            kept[0].provider_account, unattributed.provider_account,
            "{MIGRATION_KEEPS_UNATTRIBUTED_SPEND}"
        );
        assert_eq!(
            kept[0].cost, LEDGER_COST,
            "{MIGRATION_KEEPS_UNATTRIBUTED_SPEND}"
        );
        for provider_account in [LEDGER_PROVIDER_ACCOUNT, OTHER_LEDGER_PROVIDER_ACCOUNT] {
            migrated
                .record_usage(&LedgerEntry {
                    provider_account,
                    ..ledger_entry(CWD)
                })
                .unwrap();
        }
        let provider_accounts: Vec<String> = migrated
            .usage_buckets(None)
            .unwrap()
            .into_iter()
            .map(|bucket| bucket.provider_account)
            .collect();
        assert_eq!(
            provider_accounts,
            [
                unattributed.provider_account,
                OTHER_LEDGER_PROVIDER_ACCOUNT,
                LEDGER_PROVIDER_ACCOUNT
            ],
            "{PROVIDER_ACCOUNTS_SPLIT_LEDGER}"
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test_case(CACHE_WARMING_DOWNGRADE, CACHE_WARMING_PREVIOUS_SCHEMA; "cache_warming_from_thirty_one")]
    #[test_case(CALIBRATION_DOWNGRADE, CALIBRATION_PREVIOUS_SCHEMA; "token_calibration_from_thirty_two")]
    #[test_case(LEARNING_DOWNGRADE, LEARNING_PREVIOUS_SCHEMA; "learning_from_thirty_three")]
    #[test_case(LEARNING_TRANSCRIPTS_DOWNGRADE, LEARNING_TRANSCRIPTS_PREVIOUS_SCHEMA; "learning_transcripts_from_thirty_four")]
    #[test_case(SHELL_RUNS_DOWNGRADE, SHELL_RUNS_PREVIOUS_SCHEMA; "shell_runs_from_thirty_five")]
    #[test_case(BACKGROUND_TRANSCRIPTS_DOWNGRADE, BACKGROUND_TRANSCRIPTS_PREVIOUS_SCHEMA; "background_transcripts_from_thirty_eight")]
    #[test_case(SCREENING_DOWNGRADE, SCREENING_PREVIOUS_SCHEMA; "screening_from_thirty_nine")]
    #[test_case(SAVED_TOOL_OUTPUTS_DOWNGRADE, SAVED_TOOL_OUTPUTS_PREVIOUS_SCHEMA; "saved_tool_outputs_from_forty")]
    #[test_case(SHELL_HOST_DOWNGRADE, SHELL_HOST_PREVIOUS_SCHEMA; "shell_host_from_forty_two")]
    #[test_case(USAGE_NO_COST_ESTIMATE_DOWNGRADE, USAGE_NO_COST_ESTIMATE_PREVIOUS_SCHEMA; "usage_cost_estimates_from_forty_one")]
    #[test_case(SPEED_SAMPLES_DOWNGRADE, SPEED_SAMPLES_PREVIOUS_SCHEMA; "speed_samples_from_seventy_five")]
    #[test_case(computer_history_downgrade!(), NODE_RESTART_VERSION; "computer_history_from_ninety_five")]
    #[test_case(spaces_downgrade!(), COMPUTER_HISTORY_VERSION; "spaces_from_ninety_eight")]
    fn added_tables_migrate_from_the_schema_before_them(downgrade: &str, previous: i64) {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database.connection.execute_batch(downgrade).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", previous)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn sessions_from_before_spaces_belong_to_general() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(spaces_downgrade!())
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", COMPUTER_HISTORY_VERSION)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.space(), Some(spaces::GENERAL));
        assert_eq!(
            kept.messages(),
            session.messages(),
            "{MIGRATION_KEEPS_TRANSCRIPTS}"
        );
    }

    #[test_case(0; "completed")]
    #[test_case(1; "timed_out")]
    #[test_case(2; "stopped")]
    fn shell_host_migration_preserves_runs_and_predictions(outcome: i64) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        let usage = StoredTokenUsage {
            no_cost_estimate: true,
            ..PURPOSE_TURN
        };
        session.add_model_usage(OPENAI_DECISION_MODEL, LedgerPurpose::Decision, usage);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(SHELL_HOST_DOWNGRADE)
            .unwrap();
        let reading = read(&Call {
            command: SHELL_HOST_COMMAND,
            cwd: Some(CWD),
            workdir: None,
            timeout_secs: None,
        });
        let encoded = encode(&reading);
        database.connection.execute(
            "INSERT INTO shell_runs \
             (recorded_at, reading, elapsed_ms, outcome, predicted_class, confidence, predicted_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![SHELL_HOST_RECORDED_AT, encoded, SHELL_HOST_ELAPSED_MS as i64,
                outcome, SHELL_HOST_PREDICTION.0, SHELL_HOST_PREDICTION.1, SHELL_HOST_PREDICTION.2],
        ).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", SHELL_HOST_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(
            kept.messages(),
            session.messages(),
            "{MIGRATION_KEEPS_TRANSCRIPTS}"
        );
        assert_eq!(kept.usage_by_model(), session.usage_by_model());
        assert_eq!(kept.usage_by_purpose(), session.usage_by_purpose());
        let stored = migrated
            .connection
            .query_row(
                "SELECT recorded_at, reading, predicted_class, confidence, predicted_ms, host \
             FROM shell_runs",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        (
                            row.get::<_, u8>(2)?,
                            row.get::<_, f64>(3)?,
                            row.get::<_, i64>(4)?,
                        ),
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            stored,
            (SHELL_HOST_RECORDED_AT, encoded, SHELL_HOST_PREDICTION, None)
        );
        let runs = ShellRuns::open(&state).unwrap().newest(2).unwrap();
        assert_eq!(
            runs,
            [ShellRun {
                reading,
                host: None,
                elapsed_ms: SHELL_HOST_ELAPSED_MS,
                outcome: match outcome {
                    0 => RunOutcome::Completed,
                    1 => RunOutcome::TimedOut,
                    _ => RunOutcome::Stopped,
                },
            }]
        );
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
    }

    #[test_case(LEGACY_DECISION_MODEL, None; "legacy_unpriced_decisions")]
    #[test_case(LEGACY_DECISION_MODEL, PURPOSE_TURN.cost; "legacy_priced_decisions")]
    #[test_case(OPENAI_DECISION_MODEL, None; "provider_unpriced_decisions")]
    #[test_case(OPENAI_DECISION_MODEL, PURPOSE_TURN.cost; "provider_priced_decisions")]
    fn usage_cost_protection_migration_preserves_existing_values(model: &str, cost: Option<f64>) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        let usage = StoredTokenUsage {
            cost,
            subscription_cost: cost,
            ..PURPOSE_TURN
        };
        session.add_model_usage(model, LedgerPurpose::Decision, usage);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(USAGE_NO_COST_ESTIMATE_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", USAGE_NO_COST_ESTIMATE_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            kept.messages(),
            session.messages(),
            "{MIGRATION_KEEPS_TRANSCRIPTS}"
        );
        assert_eq!(
            kept.usage_by_model(),
            &HashMap::from([(model.to_owned(), usage)])
        );
        assert_eq!(
            kept.usage_by_purpose(),
            &HashMap::from([(LedgerPurpose::Decision.storage_name().to_owned(), usage)])
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn shell_runs_step_retires_only_shell_duration_decisions() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(SHELL_RUNS_DOWNGRADE)
            .unwrap();
        for feature in [RETIRED_FEATURE, KEPT_FEATURE] {
            database
                .connection
                .execute(
                    "INSERT INTO decisions (ts, feature, question_set_id, question_set_version, \
                     endpoint_kind, model, state, questions, latency_ms, mode, effect, meta) \
                     VALUES (0, ?1, '', '', '', '', '{}', '[]', 0, 'shadow', 'none', '{}')",
                    [feature],
                )
                .unwrap();
        }
        database
            .connection
            .pragma_update(None, "user_version", SHELL_RUNS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        let features: Vec<String> = migrated
            .connection
            .prepare("SELECT feature FROM decisions")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(features, [KEPT_FEATURE]);
    }

    #[test]
    fn shell_readings_step_replaces_feature_rows() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(BACKGROUND_TRANSCRIPTS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute_batch(crate::shell_runs::DROP_V1)
            .unwrap();
        database
            .connection
            .execute_batch(crate::shell_runs::TABLE_V1)
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO shell_runs (recorded_at, features, elapsed_ms, outcome) \
                 VALUES (0, ?1, 0, 0)",
                [FEATURE_HASHES],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", SHELL_READINGS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: i64 = migrated
            .connection
            .query_row("SELECT count(*) FROM shell_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(kept, 0, "{MIGRATION_DROPS_FEATURE_ROWS}");
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn bundled_scope_rebuild_migrates_to_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(BUNDLED_SCOPE_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute_batch(crate::automation::BUNDLED_SCOPE_MIGRATION)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", BUNDLED_SCOPE_PREVIOUS_SCHEMA + 1)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn session_scope_rebuild_migrates_to_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(SESSION_SCOPE_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute_batch(crate::automation::SESSION_SCOPE_MIGRATION)
            .unwrap();
        let rebuilt_schema = SESSION_SCOPE_PREVIOUS_SCHEMA + 1;
        database
            .connection
            .pragma_update(None, "user_version", rebuilt_schema)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(
            state
                .path()
                .join(BACKUPS_DIR)
                .join(format!("{SESSIONS_DB_FILE}.v{rebuilt_schema}.bak")),
        )
        .unwrap();
        assert_eq!(
            backup
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            rebuilt_schema,
            "{BACKUP_KEEPS_ORIGIN}"
        );
    }

    #[test]
    fn memory_nudges_migration_adds_the_table_and_keeps_the_rest() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(MEMORY_NUDGES_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", MEMORY_NUDGES_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn script_run_stores_migration_adds_the_columns_and_keeps_running_runs() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(SESSION_ARRANGEMENT_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute_batch(crate::script_runs::DROP_STORE_COLUMNS)
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO script_runs (run_id, session_id, surface, start, status, \
                     created_at, updated_at) VALUES (?1, ?2, 'code', ?3, 'running', 0, 0)",
                params![
                    RUNNING_SCRIPT_RUN,
                    session.id.as_bytes().as_slice(),
                    SCRIPT_RUN_START
                ],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", SCRIPT_RUN_STORES_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept = migrated
            .load_script_run(RUNNING_SCRIPT_RUN)
            .unwrap()
            .unwrap();
        assert_eq!(
            (kept.start.as_str(), kept.tool_use_id),
            (SCRIPT_RUN_START, None)
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{SCRIPT_RUN_STORES_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert_eq!(
            backup
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            SCRIPT_RUN_STORES_PREVIOUS_SCHEMA,
            "{BACKUP_KEEPS_ORIGIN}"
        );
        for column in SCRIPT_RUN_STORE_COLUMNS {
            let present: bool = backup
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('script_runs') WHERE name = ?1)",
                    params![column],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(!present, "{BACKUP_KEEPS_ORIGIN}");
        }
    }

    fn count_rows(connection: &Connection, query: &str) -> u32 {
        connection.query_row(query, [], |row| row.get(0)).unwrap()
    }

    /// Each query counts the rows of one kind the schema 60 step must drop,
    /// then the rows of the same table it must keep.
    #[test]
    fn workflows_migration_drops_every_workflow_row() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(WORKFLOWS_DOWNGRADE)
            .unwrap();
        let session_id = session.id.as_bytes();
        for insert in [
            "INSERT INTO workflow_runs (run_id, session_id, display_name, workflow_name, \
             source_kind, source_digest, language_version, abi_version, source, args, \
             launch_mode, status, agent_budget, usage, roster, created_at, updated_at) \
             VALUES ('run', ?1, 'run', 'run', 'user', 'run', 2, 1, '', '{}', 'build', \
             'paused', 1, '{}', '[]', 0, 0)",
            "INSERT INTO workflow_receipts (session_id, run_id, revision) VALUES (?1, 'run', 0)",
            "INSERT INTO script_runs (run_id, session_id, surface, start, status, created_at, \
             updated_at) VALUES ('workflow', ?1, 'workflow', '{}', 'running', 0, 0), \
             ('code', ?1, 'code', '{}', 'running', 0, 0)",
            "INSERT INTO cleanup_jobs (session_id, kind, next_attempt_ms) \
             VALUES (?1, 'workflow_scratch', 0)",
        ] {
            database
                .connection
                .execute(insert, params![session_id.as_slice()])
                .unwrap();
        }
        database
            .connection
            .execute_batch(
                "INSERT INTO workflow_calls (run_id, call_key, kind, request_hash, request, state, \
                 started_at) VALUES ('run', 1, 'agent', 'run', '{}', 'started', 0);
                 INSERT INTO workflow_run_events (run_id, seq, at, kind, text) \
                 VALUES ('run', 0, 0, 'log', 'run');
                 INSERT INTO script_calls (run_id, call_id, name, request, replay_safe) \
                 VALUES ('workflow', 0, 'agent', '{}', 1), ('code', 0, 'agent', '{}', 1);
                 INSERT INTO script_reports (run_id) VALUES ('workflow'), ('code');
                 INSERT INTO state (scope, key, value, updated_at) VALUES \
                 ('project', 'workflow.trust', '{}', 0), ('project', 'automation.trust', '{}', 0);",
            )
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO cleanup_jobs (session_id, kind, next_attempt_ms) \
                 VALUES (?1, 'archive', ?2)",
                params![session_id.as_slice(), i64::MAX],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", WORKFLOWS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let remaining = [
            "SELECT count(*) FROM script_runs",
            "SELECT count(*) FROM script_calls",
            "SELECT count(*) FROM script_reports",
            "SELECT count(*) FROM cleanup_jobs",
            "SELECT count(*) FROM state WHERE key LIKE '%.trust'",
        ]
        .map(|query| count_rows(&migrated.connection, query));
        assert_eq!(remaining, [1; 5], "{WORKFLOW_ROWS_DROPPED}");
    }

    #[test_case(false ; "fresh")]
    #[test_case(true ; "upgraded")]
    fn schema_refuses_workflow_values(upgraded: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        if upgraded {
            database
                .connection
                .execute_batch(WORKFLOWS_DOWNGRADE)
                .unwrap();
            database
                .connection
                .pragma_update(None, "user_version", WORKFLOWS_PREVIOUS_SCHEMA)
                .unwrap();
            drop(database);
            database = SessionDatabase::open_state(&state).unwrap();
        }
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let session_id = session.id.as_bytes();
        let error = database
            .connection
            .execute(
                "INSERT INTO script_runs (run_id, session_id, surface, start, status, \
                 created_at, updated_at) VALUES ('run', ?1, 'workflow', '{}', 'running', 0, 0)",
                params![session_id.as_slice()],
            )
            .unwrap_err();
        assert!(
            error.to_string().contains(CHECK_FAILED),
            "{WORKFLOW_VALUES_REFUSED}: {error}"
        );
    }

    #[test]
    fn script_reports_migration_adds_the_table() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(SCRIPT_REPORTS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", SCRIPT_REPORTS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(schema_objects(&migrated), schema_objects(&fresh));
    }

    #[test]
    fn script_runs_migration_adds_the_tables_and_keeps_a_readable_backup() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(SCRIPT_RUNS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", SCRIPT_RUNS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(kept.id, session.id);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{SCRIPT_RUNS_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert_eq!(
            backup
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            SCRIPT_RUNS_PREVIOUS_SCHEMA,
            "{BACKUP_KEEPS_ORIGIN}"
        );
        for table in SCRIPT_TABLES {
            let present: bool = backup
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = ?1)",
                    params![table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(!present, "{BACKUP_KEEPS_ORIGIN}");
        }
    }

    #[test]
    fn session_arrangement_migration_keeps_pins_and_backs_up_the_old_schema() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let [older, newer, unpinned] = [1, 2, 3].map(|updated_at| {
            let mut session = TestSession::new(MODEL, CWD);
            session.updated_at = updated_at;
            database.save(&session, None).unwrap();
            session.id
        });
        database
            .connection
            .execute_batch(SESSION_ARRANGEMENT_DOWNGRADE)
            .unwrap();
        for id in [older, newer] {
            database
                .connection
                .execute(
                    "UPDATE sessions SET pinned = 1 WHERE id = ?1",
                    params![id.as_bytes().as_slice()],
                )
                .unwrap();
        }
        database
            .connection
            .pragma_update(None, "user_version", SESSION_ARRANGEMENT_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let arrangements = migrated.arrangements().unwrap();
        assert_eq!(
            [newer, older, unpinned].map(|id| arrangements.get(&id).cloned()),
            [
                Some(SessionArrangement {
                    pin_order: Some(0),
                    archived_at: None
                }),
                Some(SessionArrangement {
                    pin_order: Some(1),
                    archived_at: None
                }),
                None,
            ],
            "{PINS_KEPT_NEWEST_FIRST}"
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{SESSION_ARRANGEMENT_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert!(
            backup.prepare("SELECT pin_order FROM sessions").is_err(),
            "{BACKUP_KEEPS_ORIGIN}"
        );
    }

    #[test]
    fn tool_call_record_migration_keeps_outputs_and_backs_up_the_old_schema() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.insert_tool_output(RECORDED_CALL.into(), json!(ARTIFACT_NAME));
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(TOOL_CALL_RECORD_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", TOOL_CALL_RECORD_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(
            kept.tool_outputs().get(RECORDED_CALL).map(Arc::as_ref),
            Some(&json!(ARTIFACT_NAME))
        );
        assert!(kept.tool_records().is_empty(), "{OLD_CALL_HAS_NO_RECORD}");
        assert!(kept.turn_totals().is_empty(), "{OLD_TURN_HAS_NO_TOTALS}");
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{TOOL_CALL_RECORD_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert!(
            backup.prepare("SELECT record FROM tool_outputs").is_err(),
            "{BACKUP_KEEPS_ORIGIN}"
        );
        assert!(
            backup.prepare("SELECT 1 FROM turn_totals").is_err(),
            "{BACKUP_KEEPS_ORIGIN}"
        );
    }

    #[test]
    fn commit_origins_migration_adds_the_table_and_backs_up_the_old_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(COMMIT_ORIGINS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", COMMIT_ORIGINS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{COMMIT_ORIGINS_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert!(
            backup.prepare("SELECT 1 FROM commit_origins").is_err(),
            "{BACKUP_KEEPS_ORIGIN}"
        );
    }

    #[test]
    fn memory_migration_keeps_old_rows_and_dates_built_lines_by_the_entries_before_them() {
        const SCOPE: &str = "projects/memory";
        const OWNER: &str = "builder";
        const BUILT_MS: i64 = 2_000;
        const FIRST_NOTE: &str = "a.md";
        let (_temp, state) = state_dir();
        let journal = MemoryJournal::open(&state).unwrap();
        for (name, created_ms) in [(FIRST_NOTE, 1_000), ("b.md", BUILT_MS), ("c.md", 3_000)] {
            journal
                .append(
                    SCOPE,
                    JournalChange::Note {
                        name: name.to_owned(),
                        body: name.to_owned(),
                        created_ms,
                        provenance: Default::default(),
                    },
                    &EntryOrigin::External,
                    || Ok(()),
                )
                .unwrap();
        }
        assert!(
            journal
                .claim(SCOPE, 0, 0, OWNER, BUILT_MS, BUILT_MS)
                .unwrap()
        );
        assert!(
            journal
                .store_node(SCOPE, 0, 0, OWNER, OWNER, OWNER, BUILT_MS, 0)
                .unwrap()
        );
        drop(journal);
        let database = SessionDatabase::open_state(&state).unwrap();
        database.connection.execute_batch(MEMORY_DOWNGRADE).unwrap();
        database
            .connection
            .execute(
                "INSERT INTO learning_runs (id, project, started_ms, from_ms, through_ms, outcome) \
                 VALUES (1, '/p', 1, 0, 0, 'learned')",
                [],
            )
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO learning_edits (run_id, seq, target, path, evidence) \
                 VALUES (1, 0, 'memory', ?1, '[]')",
                [FIRST_NOTE],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", MEMORY_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let run: (String, String, String) = migrated
            .connection
            .query_row(
                "SELECT kind, counts, contradicted FROM learning_runs",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            run,
            ("learn".to_owned(), "{}".to_owned(), "[]".to_owned()),
            "{OLD_RUN_KEPT}"
        );
        let edit: (String, Option<i64>) = migrated
            .connection
            .query_row("SELECT path, op FROM learning_edits", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(edit, (FIRST_NOTE.to_owned(), None), "{OLD_EDIT_KEPT}");
        let entry: (Option<String>, Option<String>, String) = migrated
            .connection
            .query_row(
                "SELECT model, evidence, body FROM memory_entries WHERE name = ?1",
                [FIRST_NOTE],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            entry,
            (None, None, FIRST_NOTE.to_owned()),
            "{OLD_ENTRY_KEPT}"
        );
        let nodes = MemoryJournal::open(&state).unwrap().nodes(SCOPE).unwrap();
        assert_eq!(nodes[0].through, Some(2), "{BACKFILLED_THROUGH}");
    }

    #[test]
    fn mail_requests_migration_matches_a_fresh_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(MAIL_REQUESTS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", MAIL_REQUESTS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn browser_profiles_migration_adds_the_tables_and_backs_up_the_old_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(BROWSER_PROFILES_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", BROWSER_PROFILES_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{BROWSER_PROFILES_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert!(
            backup.prepare("SELECT 1 FROM browser_profiles").is_err(),
            "{BACKUP_KEEPS_ORIGIN}"
        );
    }

    #[test]
    fn apps_migration_adds_the_tables() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database.connection.execute_batch(APPS_DOWNGRADE).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", APPS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn node_ids_migration_renames_legacy_node_ids_and_keeps_every_other_value() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let connection = &database.connection;
        connection
            .execute(
                "INSERT INTO agents (agent_id, node, origin_hub, persistent, generated, lifecycle, \
                 created_ms, seen_ms) VALUES (?1, ?2, ?3, 0, 0, 'active', 0, 0)",
                params![NODE_AGENT, LEGACY_NODE, LEGACY_NODE],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO memory_sync_members (collection, node) VALUES (?1, ?2), (?1, ?3)",
                params![NODE_COLLECTION, LEGACY_NODE, OWN_NODE],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO state (scope, key, value, updated_at) \
                 VALUES (?1, ?2, json_object(?3, ?4, ?5, ?6), 0)",
                params![
                    STATE_SCOPE_GLOBAL,
                    NODE_SELECTIONS_KEY,
                    LEDGER_PROVIDER,
                    format!("hub:{LEGACY_NODE}/{LEDGER_PROVIDER_ACCOUNT}"),
                    OTHER_LEDGER_PROVIDER,
                    OTHER_LEDGER_PROVIDER_ACCOUNT
                ],
            )
            .unwrap();
        connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!()
            ))
            .unwrap();
        connection
            .pragma_update(None, "user_version", NODE_IDS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        let connection = &migrated.connection;

        let agent: (String, String) = connection
            .query_row(
                "SELECT node, origin_hub FROM agents WHERE agent_id = ?1",
                [NODE_AGENT],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let members: Vec<String> = connection
            .prepare("SELECT node FROM memory_sync_members ORDER BY node")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let selections: Value = migrated
            .state_get(STATE_SCOPE_GLOBAL, NODE_SELECTIONS_KEY)
            .unwrap()
            .unwrap();
        assert_eq!(agent, (NODE_ID.to_owned(), NODE_ID.to_owned()));
        assert_eq!(members, [NODE_ID, OWN_NODE]);
        assert_eq!(
            selections,
            json!({
                LEDGER_PROVIDER: format!("hub:{NODE_ID}/{LEDGER_PROVIDER_ACCOUNT}"),
                OTHER_LEDGER_PROVIDER: OTHER_LEDGER_PROVIDER_ACCOUNT,
            })
        );
    }

    #[test]
    fn message_control_migration_keeps_history_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!(),
                agent_holder_downgrade!(),
                endpoint_usage_downgrade!(),
                reasoning_estimated_downgrade!(),
                provider_account_tables_downgrade!(),
                message_control_downgrade!()
            ))
            .unwrap();
        db.connection.execute_batch(
            "INSERT INTO messages (sender_route, message_id, kind, topic, sender_session,
                 sender_name, sender_mode, sender_permission, external, text, created_ms)
             VALUES ('route', 'id', 'topic', 'ci.failures', 'sender', 'CI', 'build', 'ask', 0, 'old', 1);"
        ).unwrap();
        db.connection
            .pragma_update(None, "user_version", 83)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(schema_objects(&migrated), fresh);
        let counts: (i64, i64, i64) = migrated.connection.query_row(
            "SELECT (SELECT COUNT(*) FROM messages WHERE text = 'old'),
                    (SELECT COUNT(*) FROM message_topics), (SELECT COUNT(*) FROM owner_message_reads)",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(counts, (1, 0, 0));
    }

    #[test]
    fn agent_holder_migration_keeps_every_agent_without_a_holder() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!(),
                agent_holder_downgrade!(),
                "INSERT INTO agents (agent_id, node, origin_hub, persistent, generated, lifecycle,
                     created_ms, seen_ms)
                 VALUES ('agt_old', 'node', 'hub', 0, 1, 'active', 1, 1);"
            ))
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", ENDPOINT_USAGE_VERSION)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(schema_objects(&migrated), fresh);
        let holder: Option<String> = migrated
            .connection
            .query_row(
                "SELECT holder_session FROM agents WHERE agent_id = 'agt_old'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(holder, None);
    }

    #[test]
    fn computers_migration_adds_an_empty_table_matching_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!()
            ))
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", SESSION_PROJECTIONS_VERSION)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(schema_objects(&migrated), fresh);
        let count: i64 = migrated
            .connection
            .query_row("SELECT count(*) FROM computers", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn computer_lifecycles_migration_keeps_each_computer_independent_and_matches_the_fresh_schema()
    {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                "INSERT INTO computers (computer_id, name, backend, image_ref, created_by, \
                     created_ms, used_ms, settings) \
                 VALUES ('pc_old', 'old', 'fake', 'image', 'user', 1, 1, '{}');"
            ))
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", COMPUTERS_VERSION)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(schema_objects(&migrated), fresh);
        let kept: (String, String, i64, i64, String) = migrated
            .connection
            .query_row(
                "SELECT c.name, l.kind, l.boot, l.revision, l.boot_purpose FROM computers c \
                 JOIN computer_lifecycles l USING (computer_id)",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            kept,
            (
                "old".to_owned(),
                "independent".to_owned(),
                0,
                0,
                "unconfirmed".to_owned()
            )
        );
    }

    #[test]
    fn inference_migration_preserves_spend_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.record_usage(&ledger_entry(CWD)).unwrap();
        let before = db.usage_buckets(None).unwrap();
        db.connection.execute_batch(inference_downgrade!()).unwrap();
        db.connection
            .pragma_update(None, "user_version", TEMPLATE_MIRRORS_VERSION)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(schema_objects(&migrated), fresh);
        assert_eq!(migrated.usage_buckets(None).unwrap(), before);
    }

    #[test]
    fn hub_firewall_profiles_migration_keeps_each_profile_local_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                "INSERT INTO computer_firewall_profiles (name, policy, revision, updated_ms) \
                 VALUES ('web', '{}', 3, 1);"
            ))
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", COMPUTER_LIFECYCLES_VERSION)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(schema_objects(&migrated), fresh);
        let kept: (String, i64, String, Option<String>) = migrated
            .connection
            .query_row(
                "SELECT name, revision, source, hub_profile_id FROM computer_firewall_profiles",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(kept, ("web".to_owned(), 3, "local".to_owned(), None));
    }

    #[test]
    fn template_mirrors_migration_keeps_published_versions_local() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                "INSERT INTO computers (computer_id, name, backend, image_ref, created_by, \
                     created_ms, used_ms, settings) \
                 VALUES ('pc_old', 'old', 'fake', 'image', 'user', 1, 1, '{}'); \
                 INSERT INTO computer_templates VALUES ('pc_old', 'old', 1, 1, 3, 1); \
                 INSERT INTO computer_template_systems (template_id,version,state,artifact,size_bytes,notes,sealed_ms) \
                 VALUES ('pc_old', 1, 'published', '{}', 0, '', 1);"
            ))
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", HUB_FIREWALL_PROFILES_VERSION)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(schema_objects(&migrated), fresh);
        let local: bool = migrated.connection.query_row(
            "SELECT json_extract(source,'$')='local' AND manager IS NULL AND NOT kept_for_pinned \
             FROM computer_templates JOIN computer_template_systems USING(template_id) WHERE current_version=version",
            [], |row| row.get(0)).unwrap();
        assert!(local);
    }

    #[test]
    fn used_here_migration_keeps_every_collection_used_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        let scope = Collection::new(SHARED_COLLECTION).unwrap().scope();
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!(),
                agent_holder_downgrade!(),
                endpoint_usage_downgrade!(),
                reasoning_estimated_downgrade!(),
                provider_account_tables_downgrade!(),
                efficiency_downgrade!(),
                peer_names_downgrade!(),
                memory_used_here_downgrade!()
            ))
            .unwrap();
        db.connection
            .execute(
                "INSERT INTO memory_collections (scope, kind, created_by, created_ms, updated_ms) \
                 VALUES (?1, 'shared', 'operator', 0, 0)",
                [&scope],
            )
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", USED_HERE_PREVIOUS_SCHEMA)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(schema_objects(&migrated), fresh);
        let used: bool = migrated
            .connection
            .query_row(
                "SELECT used_here FROM memory_collections WHERE scope = ?1",
                [&scope],
                |row| row.get(0),
            )
            .unwrap();
        assert!(used);
    }

    #[test]
    fn reasoning_estimated_migration_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!(),
                agent_holder_downgrade!(),
                endpoint_usage_downgrade!(),
                reasoning_estimated_downgrade!()
            ))
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", PROVIDER_ACCOUNTS_VERSION)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(schema_objects(&migrated), fresh);
    }

    #[test]
    fn efficiency_migration_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!(),
                agent_holder_downgrade!(),
                endpoint_usage_downgrade!(),
                reasoning_estimated_downgrade!(),
                provider_account_tables_downgrade!(),
                efficiency_downgrade!()
            ))
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", EFFICIENCY_PREVIOUS_SCHEMA)
            .unwrap();
        drop(db);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(schema_objects(&migrated), fresh);
    }

    #[test]
    fn placement_review_migration_matches_fresh_schema() {
        let (_temp, state) = state_dir();
        let db = SessionDatabase::open_state(&state).unwrap();
        let fresh = schema_objects(&db);
        db.connection
            .execute_batch(memory_placement_downgrade!())
            .unwrap();
        db.connection
            .pragma_update(None, "user_version", 77)
            .unwrap();
        drop(db);
        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(schema_objects(&migrated), fresh);
    }

    #[test]
    fn memory_collections_migration_backfills_known_collections_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let connection = &database.connection;
        connection
            .execute_batch(MEMORY_COLLECTIONS_DOWNGRADE)
            .unwrap();
        connection
            .execute_batch("ALTER TABLE memory_sync_forgotten ADD COLUMN folder TEXT")
            .unwrap();
        let scope = |name: &str| Collection::new(name).unwrap().scope();
        for (seq, written) in [
            scope(DEFAULT_COLLECTION),
            scope(WRITTEN_COLLECTION),
            PROJECT_SCOPE.to_owned(),
        ]
        .iter()
        .enumerate()
        {
            connection
                .execute(
                    "INSERT INTO memory_entries (scope, seq, kind, name, heading, origin, \
                     created_ms, body) VALUES (?1, ?2, 'note', 'a.md', '', 'external', 0, '')",
                    params![written, seq as i64],
                )
                .unwrap();
        }
        connection
            .execute(
                "INSERT INTO memory_sync_members (collection, node) VALUES (?1, ?2)",
                params![SHARED_COLLECTION, MEMBER_NODE],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO memory_sync_accepted (collection, hub, accepted_ms) VALUES (?1, ?2, 0)",
                params![ACCEPTED_COLLECTION, ACCEPTING_HUB],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO memory_sync_heads (collection, version) VALUES (?1, 1), (?2, 1)",
                params![HEADED_COLLECTION, SHARED_COLLECTION],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", MEMORY_COLLECTIONS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let rows: Vec<(String, String, String, bool, String, Option<String>)> = migrated
            .connection
            .prepare(
                "SELECT scope, kind, description, everywhere, created_by, origin_node \
                 FROM memory_collections ORDER BY scope",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let shared = |name: &str, description: &str, hub: Option<&str>| {
            (
                scope(name),
                CollectionKind::Shared.to_string(),
                description.to_owned(),
                true,
                CreatedBy::System.to_string(),
                hub.map(str::to_owned),
            )
        };
        assert_eq!(
            rows,
            [
                shared(DEFAULT_COLLECTION, DEFAULT_DESCRIPTION, None),
                shared(HEADED_COLLECTION, "", None),
                shared(ACCEPTED_COLLECTION, "", Some(ACCEPTING_HUB)),
                shared(SHARED_COLLECTION, "", None),
                shared(WRITTEN_COLLECTION, "", None),
            ],
            "{BACKFILLED}"
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn project_registry_migration_adds_the_tables_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", PROJECT_REGISTRY_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn app_session_uses_migration_keeps_session_runs_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let app = database.install_app(INSTALLED_APP).unwrap();
        database
            .begin_app_run(RunStart {
                installation: app,
                revision: INSTALLED_APP,
                tool: INSTALLED_APP,
                principal: AppPrincipal::Session,
                principal_id: Some(APP_SESSION),
                input_digest: None,
            })
            .unwrap();
        database
            .connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", APP_SESSION_USES_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let users = migrated.app_session_users(app, 1).unwrap();
        assert_eq!(
            users
                .iter()
                .map(|user| (user.session.as_str(), user.via))
                .collect::<Vec<_>>(),
            [(APP_SESSION, SessionUse::Run)],
            "{SESSION_RUNS_KEPT}"
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn app_activity_migration_keeps_installed_apps_at_zero_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let app = database.install_app(INSTALLED_APP).unwrap();
        let installed = database.app_installation(INSTALLED_APP).unwrap().unwrap();
        database
            .pause_app_triggers(app, &[PAUSED_TRIGGER], PAUSED_TRIGGER)
            .unwrap();
        database
            .connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!(),
                app_activity_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", APP_ACTIVITY_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            migrated.app_installation(INSTALLED_APP).unwrap(),
            Some(installed),
            "{APP_KEPT_AT_ZERO}"
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn hooks_migration_drops_every_automation_row_and_matches_the_fresh_schema() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let connection = &database.connection;
        connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!(),
                app_activity_downgrade!(),
                hooks_downgrade!()
            ))
            .unwrap();
        let session_id = session.id.as_bytes();
        connection
            .execute(
                "INSERT INTO automation_bindings (session_id, automation, scope, origin, armed, \
                 args, state, limiter, schedule, work_cursor, created_ms, updated_ms) \
                 VALUES (?1, ?2, 'session', 'manual', 1, '{}', '{}', '{}', '{}', '{}', 0, 0)",
                params![session_id.as_slice(), LEGACY_AUTOMATION],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO automation_sources (session_id, digest, created_ms, source) \
                 VALUES (?1, ?2, 0, '')",
                params![session_id.as_slice(), RELOCATION_DIGEST],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO automation_firings (fire_id, session_id, automation, digest, \
                 trigger_kind, trigger_index, consumed, event_cut, event, status, queued_ms) \
                 VALUES (?1, ?2, ?3, ?4, 'idle', 0, 0, 0, '{}', 'queued', 0)",
                params![
                    RELOCATION_FIRING,
                    session_id.as_slice(),
                    LEGACY_AUTOMATION,
                    RELOCATION_DIGEST
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO automation_actions (fire_id, seq, kind, request_hash, request_cut, \
                 request, status, started_ms) VALUES (?1, 0, 'message', 'hash', 0, '{}', 'queued', 0)",
                params![RELOCATION_FIRING],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO script_runs (run_id, session_id, surface, owner, start, status, \
                 created_at, updated_at) VALUES (?1, ?2, 'automation', ?3, '{}', 'running', 0, 0)",
                params![
                    LEGACY_AUTOMATION_RUN,
                    session_id.as_slice(),
                    LEGACY_AUTOMATION
                ],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", HOOKS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        for table in AUTOMATION_TABLES {
            let exists: bool = migrated
                .connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = ?1)",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(!exists, "{AUTOMATION_TABLES_DROPPED}");
        }
        let runs: u32 = migrated
            .connection
            .query_row("SELECT count(*) FROM script_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(runs, 0, "{AUTOMATION_TABLES_DROPPED}");
        assert!(migrated.load_hook_bindings(session.id).unwrap().is_empty());
        let sessions: u32 = migrated
            .connection
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 1);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn call_state_migration_keeps_journaled_calls_uncharged_and_not_started() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(CALL_STATE_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO script_runs (run_id, session_id, surface, start, status, created_at, \
                 updated_at) VALUES ('code', ?1, 'code', '{}', 'running', 0, 0)",
                params![session.id.as_bytes().as_slice()],
            )
            .unwrap();
        database
            .connection
            .execute_batch(
                "INSERT INTO script_calls (run_id, call_id, name, request, replay_safe, seq, ok, \
                 result, at_us) VALUES ('code', 0, 'agent', 'request', 1, 0, 1, 'null', 0), \
                 ('code', 1, 'agent', 'request', 0, NULL, NULL, NULL, NULL);",
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", CALL_STATE_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let calls = migrated.load_script_calls("code").unwrap();
        let kept: Vec<_> = calls
            .iter()
            .map(|call| {
                (
                    call.call_id,
                    call.replay_safe,
                    call.charged,
                    call.handle.as_deref(),
                    call.settlement.is_some(),
                )
            })
            .collect();
        assert_eq!(
            kept,
            [(0, true, false, None, true), (1, false, false, None, false)],
            "{OLD_CALL_KEPT}"
        );
    }

    #[test]
    fn local_sessions_migration_deletes_remote_sessions_as_a_delete_would() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session_record =
            PermissionRuleRecord::conversation(command_rule(PermissionLifetime::Conversation))
                .unwrap();
        let mut local = searchable_session();
        local.meta.pending_revert = Some(super::super::PendingConversationRevert {
            original_head: None,
            target_head: None,
            file_status: None,
        });
        local.meta.structured_permission_rules = vec![session_record.clone()];
        let unbound = searchable_session();
        let remote = searchable_session();
        let sandbox = searchable_session();
        let control = searchable_session();
        for session in [&local, &unbound, &remote, &sandbox, &control] {
            database.save(session, None).unwrap();
        }
        let global_record = PermissionState::open(&state)
            .unwrap()
            .insert(
                Some(PathBuf::from(CWD)),
                command_rule(PermissionLifetime::Project),
            )
            .unwrap();
        let outputs = ToolOutputStore::new(state.clone());
        let card = database
            .create_card(
                Path::new(CWD),
                NewCard {
                    title: CARD_TITLE.to_owned(),
                    ..NewCard::default()
                },
            )
            .unwrap();
        let gone = [remote.id, sandbox.id, control.id];
        for id in gone {
            outputs.put(id, SEARCHED_WORD).unwrap();
            database
                .link_card_session(Path::new(CWD), card.id, id, LinkKind::Launched)
                .unwrap();
            let task = id.to_string();
            database
                .connection
                .execute(
                    "INSERT INTO background_tasks (session_id, invocation_id, payload, bytes) \
                     VALUES (?1, ?2, '{}', 2)",
                    params![id.as_bytes().as_slice(), task],
                )
                .unwrap();
            database
                .connection
                .execute(
                    "INSERT INTO background_transcripts \
                     (session_id, invocation_id, payload, byte_count) VALUES (?1, ?2, x'00', 1)",
                    params![id.as_bytes().as_slice(), task],
                )
                .unwrap();
            database
                .connection
                .execute(
                    "INSERT INTO agent_sessions (agent_id, session_id, generation, bound_ms) \
                     VALUES (?1, ?1, 1, 0)",
                    params![task],
                )
                .unwrap();
        }
        database
            .catch_up_history(&HistoryScope::All, Instant::now() + CATCH_UP_BUDGET)
            .unwrap();
        write_workspace_tabs(
            &state,
            Path::new(CWD),
            &WorkspaceTabs {
                open: vec![remote.id, local.id, sandbox.id],
                focused: Some(remote.id),
            },
        )
        .unwrap();
        database.delete(control.id, None).unwrap();
        let seeded = tables_holding(&database.connection, remote.id);
        for table in SEEDED_SESSION_TABLES {
            assert!(seeded.contains(table), "{table}");
        }
        let connection = &database.connection;
        connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!(),
                app_activity_downgrade!(),
                hooks_downgrade!(),
                apps_downgrade!(),
                usage_place_downgrade!(),
                remote_content_downgrade!(),
                credential_tables_downgrade!(),
                local_sessions_downgrade!()
            ))
            .unwrap();
        let identity = remote_identity();
        let remote_selector = json!({"match": "remote_subtree", "identity": identity, "scope": []});
        let mut remote_workcell = serde_json::to_value(&session_record).unwrap();
        remote_workcell["id"] = json!(RuleId::generate().to_string());
        remote_workcell["rule"]["subject"] = json!({
            "kind": "remote_workcell", "identity": identity, "tool": "file_read",
            "contract": "file.read.v1",
        });
        remote_workcell["rule"]["executor"] = json!("remote_workcell");
        remote_workcell["rule"]["resources"] = json!([{
            "kind": {"kind": "remote_file", "identity": identity},
            "selector": {"match": "remote_resource", "identity": identity, "scope": ["file"]},
            "access": "read",
        }]);
        let mut remote_attribute = serde_json::to_value(&session_record).unwrap();
        remote_attribute["id"] = json!(RuleId::generate().to_string());
        remote_attribute["rule"]["resources"][0]["attributes"] = json!({"cwd": remote_selector});
        let with_remote = |record: &PermissionRuleRecord| {
            let mut records = vec![serde_json::to_value(record).unwrap()];
            for remote in [&remote_workcell, &remote_attribute] {
                let mut remote = remote.clone();
                remote["project"] = json!(record.project);
                remote["rule"]["lifetime"] = json!(record.rule.lifetime);
                records.push(remote);
            }
            Value::Array(records).to_string()
        };
        connection
            .execute(
                "UPDATE state SET value = ?3 WHERE scope = ?1 AND key = ?2",
                params![
                    STATE_SCOPE_GLOBAL,
                    PERMISSION_RULES_KEY,
                    with_remote(&global_record)
                ],
            )
            .unwrap();
        let plan_target = json!({"kind": "plan_ref", "reference": PLAN_ID});
        for (id, source) in [
            (local.id, LOCAL_SOURCE),
            (remote.id, REMOTE_WORKSPACE_SOURCE),
            (sandbox.id, SANDBOX_WORKSPACE_SOURCE),
        ] {
            connection
                .execute(
                    "UPDATE sessions SET workspace_source = ?2 WHERE id = ?1",
                    params![id.as_bytes().as_slice(), source],
                )
                .unwrap();
        }
        for (id, path, value) in [
            (
                local.id,
                format!("$.{PERMISSION_METADATA_KEY}"),
                with_remote(&session_record),
            ),
            (
                unbound.id,
                "$.plan_target".to_owned(),
                plan_target.to_string(),
            ),
            (
                unbound.id,
                "$.plan_path".to_owned(),
                json!(PLAN_PATH).to_string(),
            ),
        ] {
            connection
                .execute(
                    "UPDATE sessions SET \
                     logical_bytes = logical_bytes - length(CAST(metadata AS BLOB)) \
                     + length(CAST(json_set(metadata, ?2, json(?3)) AS BLOB)), \
                     metadata = json_set(metadata, ?2, json(?3)) WHERE id = ?1",
                    params![id.as_bytes().as_slice(), path, value],
                )
                .unwrap();
        }
        let project = project_scope(Path::new(CWD));
        connection
            .execute(
                "INSERT OR REPLACE INTO state VALUES \
                 ('remote-asset:origin', 'trusted', 'true', 0), \
                 (?1, 'sandbox.last_source', '\"sbx\"', 0), \
                 (?1, 'ui.workbench', '{\"sidebar\":\"transfer\",\"width\":30}', 0)",
                params![project],
            )
            .unwrap();
        let bytes_beside_metadata = |connection: &Connection, id: SessionId| -> i64 {
            connection
                .query_row(
                    "SELECT logical_bytes - length(CAST(metadata AS BLOB)) FROM sessions \
                     WHERE id = ?1",
                    params![id.as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let kept = [local.id, unbound.id];
        let bytes_before = kept.map(|id| bytes_beside_metadata(connection, id));
        let clock_before = database.board_clock(Path::new(CWD)).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", LOCAL_SESSIONS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let mut survivors: Vec<_> = migrated
            .local_session_locations()
            .unwrap()
            .into_iter()
            .map(|session| session.id)
            .collect();
        survivors.sort_unstable();
        let mut expected = kept.to_vec();
        expected.sort_unstable();
        assert_eq!(survivors, expected, "{LOCAL_SESSIONS_KEPT}");
        let connection = &migrated.connection;
        let deleted_like_control = tables_holding(connection, control.id);
        let cleanup_kinds = |id: SessionId| -> Vec<String> {
            connection
                .prepare("SELECT kind FROM cleanup_jobs WHERE session_id = ?1 ORDER BY kind")
                .unwrap()
                .query_map(params![id.as_bytes().as_slice()], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        for id in [remote.id, sandbox.id] {
            assert_eq!(
                tables_holding(connection, id),
                deleted_like_control,
                "{REMOTE_SESSION_DELETED}"
            );
            assert_eq!(
                cleanup_kinds(id),
                cleanup_kinds(control.id),
                "{REMOTE_SESSION_DELETED}"
            );
        }
        assert!(
            migrated.board_clock(Path::new(CWD)).unwrap() > clock_before,
            "{REMOTE_SESSION_DELETED}"
        );
        assert!(
            migrated.board(Path::new(CWD)).unwrap().cards[0]
                .sessions
                .is_empty(),
            "{REMOTE_SESSION_DELETED}"
        );
        let bindings: i64 = connection
            .query_row("SELECT count(*) FROM agent_sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(bindings, gone.len() as i64, "{SHARED_ROWS_KEPT}");
        assert_eq!(
            read_workspace_tabs(&state, Path::new(CWD)).unwrap(),
            Some(WorkspaceTabs {
                open: vec![local.id],
                focused: Some(local.id),
            }),
            "{DELETED_TABS_CLOSED}"
        );
        let found: HashSet<_> = migrated
            .search_history(&HistoryQuery::new(SEARCHED_WORD, HistoryScope::All))
            .unwrap()
            .hits
            .into_iter()
            .map(|hit| hit.reference.session)
            .collect();
        assert_eq!(found, HashSet::from(kept), "{LOCAL_HISTORY_FOUND}");
        let facts = migrated.session_facts(Some(CWD)).unwrap();
        assert!(
            facts
                .iter()
                .any(|fact| fact.id == local.id && fact.pending_revert),
            "{REVERT_HOLDER_KEPT}"
        );
        assert_eq!(
            read_inventory(&state).unwrap(),
            [global_record],
            "{REMOTE_RULES_DROPPED}"
        );
        let local_meta = migrated.load::<Value, Value, Value>(local.id).unwrap().meta;
        assert_eq!(
            local_meta.structured_permission_rules,
            [session_record],
            "{REMOTE_RULES_DROPPED}"
        );
        let unbound_meta = migrated
            .load::<Value, Value, Value>(unbound.id)
            .unwrap()
            .meta;
        assert_eq!(
            (unbound_meta.plan_target, unbound_meta.plan_path),
            (None, None),
            "{PLAN_REF_DROPPED}"
        );
        assert_eq!(
            kept.map(|id| bytes_beside_metadata(connection, id)),
            bytes_before
        );
        let retired: i64 = connection
            .query_row(
                "SELECT count(*) FROM state \
                 WHERE scope LIKE 'remote-asset:%' OR key = 'sandbox.last_source'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(retired, 0, "{RETIRED_STATE_DROPPED}");
        let workbench: String = connection
            .query_row(
                "SELECT value FROM state WHERE scope = ?1 AND key = 'ui.workbench'",
                params![project],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&workbench).unwrap(),
            json!({"sidebar": "explorer", "width": 30}),
            "{TRANSFER_VIEW_RESET}"
        );
    }

    fn searchable_session() -> Session<Value, Value, Value> {
        let mut session = Session::new(MODEL, CWD);
        session.replace_messages(vec![json!({
            "type": "user", "text": SEARCHED_WORD, "origin": "turn",
            "id": ItemId::generate().to_string(),
        })]);
        session
    }

    fn command_rule(lifetime: PermissionLifetime) -> StructuredPermissionRule {
        StructuredPermissionRule {
            subject: PermissionSubject::Native {
                owner: RULE_OWNER.into(),
                contract: RULE_CONTRACT.into(),
            },
            executor: PermissionExecutorKind::Native,
            resources: vec![PermissionResourceConstraint {
                kind: PermissionResourceKind::Command,
                selector: PermissionResourceSelector::Digest {
                    digest: RULE_DIGEST.into(),
                },
                access: Some(PermissionResourceAccess::Execute),
                protected: Some(false),
                attributes: BTreeMap::new(),
            }],
            arguments: PermissionArgumentConstraint::Exact {
                digest: RULE_DIGEST.into(),
            },
            lifetime,
            effect: StructuredPermissionEffect::Allow,
            family: None,
        }
    }

    /// A remote workspace's identity as schema 65 stored it in a rule.
    fn remote_identity() -> Value {
        let authority = json!({
            "version": 2,
            "trust_anchor": REMOTE_WORKSPACE_SOURCE,
            "server_id": "server",
            "workspace_id": "workspace",
            "workspace_generation": "generation",
            "resource_namespace_version": "namespace",
        });
        json!({
            "authority": authority,
            "principal": {"authority": authority, "subject": "principal"},
            "project": {"authority": authority, "key": "project"},
        })
    }

    /// Every table with a row whose `session_id` is the session's.
    fn tables_holding(connection: &Connection, id: SessionId) -> BTreeSet<String> {
        let tables: Vec<String> = connection
            .prepare(
                "SELECT schema.name FROM sqlite_schema AS schema \
                 JOIN pragma_table_info(schema.name) AS info \
                 WHERE schema.type = 'table' AND info.name = 'session_id'",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        tables
            .into_iter()
            .filter(|table| {
                connection
                    .query_row(
                        &format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE session_id = ?1)"),
                        params![id.as_bytes().as_slice()],
                        |row| row.get(0),
                    )
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn worktree_origins_migration_adds_the_table_and_backs_up_the_old_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(WORKTREE_ORIGINS_DOWNGRADE)
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", WORKTREE_ORIGINS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{WORKTREE_ORIGINS_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert!(
            backup.prepare("SELECT 1 FROM worktree_origins").is_err(),
            "{BACKUP_KEEPS_ORIGIN}"
        );
    }

    #[test]
    fn board_migration_adds_the_tables_and_backs_up_the_old_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database.connection.execute_batch(BOARD_DOWNGRADE).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", BOARD_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(
            state
                .path()
                .join(BACKUPS_DIR)
                .join(format!("{SESSIONS_DB_FILE}.v{BOARD_PREVIOUS_SCHEMA}.bak")),
        )
        .unwrap();
        assert!(
            backup.prepare("SELECT 1 FROM board_cards").is_err(),
            "{BACKUP_KEEPS_ORIGIN}"
        );
    }

    #[test]
    fn sessions_listing_migration_adds_the_index() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!(),
                app_activity_downgrade!(),
                hooks_downgrade!(),
                apps_downgrade!(),
                usage_place_downgrade!(),
                remote_content_downgrade!(),
                credential_tables_downgrade!(),
                local_sessions_downgrade!(),
                call_state_downgrade!(),
                mail_requests_downgrade!(),
                browser_profiles_downgrade!(),
                memory_downgrade!(),
                turn_invocations_downgrade!(),
                workflows_downgrade!(),
                worktree_origins_downgrade!(),
                messaging_downgrade!(),
                sessions_listing_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", prefixed_ids::VERSION)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test_case(LISTING_FINGERPRINT_QUERY, LISTING_INDEX ; "fingerprint")]
    #[test_case(LOCAL_SESSION_LOCATIONS_QUERY, LISTING_INDEX ; "locations")]
    #[test_case(LOCAL_SESSION_PAGE_QUERY, LISTING_INDEX ; "page")]
    #[test_case(OUTSIDE_GENERAL_QUERY, SPACE_INDEX ; "outside_general")]
    fn a_session_listing_reads_only_its_index(query: &str, index: &str) {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let mut statement = database
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
            .unwrap();
        let unbound = vec![SqlValue::Null; statement.parameter_count()];
        let plan: Vec<String> = statement
            .query_map(params_from_iter(unbound), |row| row.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();

        assert!(
            plan.iter()
                .any(|step| step.contains(&format!("COVERING INDEX {index}"))),
            "{plan:?}"
        );
    }

    #[test]
    fn a_call_output_read_searches_the_call_ids_not_the_whole_session() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        let mut statement = database
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {CALL_OUTPUTS_QUERY}"))
            .unwrap();
        let unbound = vec![SqlValue::Null; statement.parameter_count()];
        let searches: Vec<String> = statement
            .query_map(params_from_iter(unbound), |row| row.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .filter(|step| step.starts_with("SEARCH"))
            .collect();

        assert_eq!(searches.len(), 2, "{searches:?}");
        assert!(
            searches.iter().all(|step| step.contains("tool_id")),
            "{searches:?}"
        );
    }

    #[test]
    fn messaging_migration_adds_the_tables_keeps_messages_and_backs_up_the_old_schema() {
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(MESSAGING_DOWNGRADE)
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO messages (sender_route, message_id, kind, sender_session, sender_name,
                     sender_mode, sender_permission, external, text, created_ms)
                 VALUES ('route', 'message', 'broadcast', 'session', 'name', 'build', 'ask', 1,
                     'text', 1)",
                [],
            )
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", MESSAGING_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let provenance: (Option<String>, Option<String>, Option<String>, bool) = migrated
            .connection
            .query_row(
                "SELECT sender_node, sender_token, sender_node_label, sender_hold FROM messages",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(provenance, (None, None, None, false));
        let internal_groups: i64 = migrated
            .connection
            .query_row(
                "SELECT count(*) FROM work_groups WHERE internal = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(internal_groups, 1);
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{MESSAGING_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert_eq!(
            backup
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            MESSAGING_PREVIOUS_SCHEMA
        );
        for table in MESSAGING_TABLES {
            assert!(
                backup.prepare(&format!("SELECT 1 FROM {table}")).is_err(),
                "{BACKUP_KEEPS_ORIGIN}"
            );
        }
    }

    #[test_case(true; "committed_save")]
    #[test_case(false; "stale_save")]
    fn a_journal_commits_only_with_its_session_save(fresh: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let first = database.save(&session, None).unwrap();
        let mut stale = session.clone();
        if !fresh {
            session.push_message(TestMessage(JOURNAL_CURRENT.into()));
            database.save(&session, Some(&first)).unwrap();
        }
        stale.push_message(TestMessage(JOURNAL_STALE.into()));
        let identity = AgentId::generate();
        let entry = JournalEntry {
            identity,
            sender_route: PIN_ROUTE.into(),
            message_id: PIN_ALIAS.into(),
            digest: [1; mail_journal::DIGEST_BYTES],
            status: JournalStatus::Delivered,
            now_ms: PIN_CREATED_MS as u64,
            owed: None,
        };
        let saved = database.save_with_journal(&stale, Some(&first), &[], &[entry]);
        assert_eq!(
            saved
                .map(|_| ())
                .map_err(|error| matches!(error, SessionError::ConcurrentSessionWriter { .. })),
            if fresh { Ok(()) } else { Err(true) }
        );
        let journaled = MailJournal::open(&state)
            .unwrap()
            .lookup(&identity, PIN_ROUTE, PIN_ALIAS)
            .unwrap();
        assert_eq!(journaled.is_some(), fresh);
    }

    fn turn_request(cost_usd: Option<f64>) -> TurnTotals {
        TurnTotals {
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 30,
            cache_read_input_tokens: 40,
            cost_usd,
            model: TURN_MODEL.into(),
            provider: TURN_PROVIDER.into(),
            duration_ms: None,
        }
    }

    #[test_case(false ; "rewritten_whole")]
    #[test_case(true ; "saved_request_by_request")]
    fn a_turns_totals_are_stored_as_they_grow(delta: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let (prompt, later) = (MessageId::generate(), MessageId::generate());
        session.push_message(TestMessage(prompt.to_string()));
        session.add_turn_request(prompt, turn_request(Some(TURN_COST_USD)));
        let cursor = database.save(&session, None).unwrap();
        session.add_turn_request(prompt, turn_request(Some(TURN_COST_USD)));
        let cursor = database.save(&session, delta.then_some(&cursor)).unwrap();
        session.end_turn(prompt, TURN_DURATION_MS);
        session.push_message(TestMessage(later.to_string()));
        session.add_turn_request(later, turn_request(None));
        let cursor = database.save(&session, delta.then_some(&cursor)).unwrap();
        let grown: TestSession = database.load(session.id).unwrap();
        session.truncate_messages(1);
        database.save(&session, delta.then_some(&cursor)).unwrap();

        let rewound: TestSession = database.load(session.id).unwrap();

        assert_eq!(
            grown.turn_totals()[&prompt].duration_ms,
            Some(TURN_DURATION_MS)
        );
        assert_eq!(grown.turn_totals()[&later].cost_usd, None);
        assert_eq!(
            rewound.turn_totals(),
            session.turn_totals(),
            "{TURN_TOTALS_KEPT}"
        );
        assert_eq!(
            rewound.turn_totals().keys().collect::<Vec<_>>(),
            [&prompt],
            "{DROPPED_TURN_FORGOTTEN}"
        );
    }

    #[test_case(false ; "rewritten_whole")]
    #[test_case(true ; "saved_request_by_request")]
    fn a_subagent_turns_totals_survive_a_reload_and_a_rewind(delta: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let (prompt, child_prompt) = (MessageId::generate(), MessageId::generate());
        session.push_message(TestMessage(prompt.to_string()));
        session.add_turn_request(prompt, turn_request(Some(TURN_COST_USD)));
        session.add_subagent_turn_request(
            CHILD_INVOCATION,
            child_prompt,
            turn_request(Some(TURN_COST_USD)),
        );
        let cursor = database.save(&session, None).unwrap();
        session.end_subagent_turn(CHILD_INVOCATION, child_prompt, TURN_DURATION_MS);
        let cursor = database.save(&session, delta.then_some(&cursor)).unwrap();
        session.truncate_messages(0);
        database.save(&session, delta.then_some(&cursor)).unwrap();

        let rewound: TestSession = database.load(session.id).unwrap();

        assert_eq!(
            rewound.subagent_turn_totals(),
            session.subagent_turn_totals(),
            "{SUBAGENT_TURN_KEPT}"
        );
        assert_eq!(
            rewound.subagent_turn_totals()[CHILD_INVOCATION][&child_prompt].duration_ms,
            Some(TURN_DURATION_MS),
            "{SUBAGENT_TURN_KEPT}"
        );
        assert!(rewound.turn_totals().is_empty(), "{MAIN_TURNS_ONLY}");
        assert_eq!(
            database
                .subagent_turn_totals(session.id, child_prompt)
                .unwrap()
                .and_then(|totals| totals.duration_ms),
            Some(TURN_DURATION_MS),
            "{SUBAGENT_TURN_KEPT}"
        );
    }

    #[test]
    fn a_main_conversation_turn_is_not_read_as_a_subagents() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let prompt = MessageId::generate();
        session.push_message(TestMessage(prompt.to_string()));
        session.add_turn_request(prompt, turn_request(None));
        database.save(&session, None).unwrap();

        let totals = database.subagent_turn_totals(session.id, prompt).unwrap();

        assert_eq!(totals, None, "{MAIN_TURNS_ONLY}");
    }

    #[test]
    fn turn_invocations_migration_keeps_turns_as_the_main_conversations() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let prompt = MessageId::generate();
        session.push_message(TestMessage(prompt.to_string()));
        session.add_turn_request(prompt, turn_request(Some(TURN_COST_USD)));
        session.end_turn(prompt, TURN_DURATION_MS);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!(),
                app_activity_downgrade!(),
                hooks_downgrade!(),
                apps_downgrade!(),
                usage_place_downgrade!(),
                remote_content_downgrade!(),
                credential_tables_downgrade!(),
                local_sessions_downgrade!(),
                call_state_downgrade!(),
                mail_requests_downgrade!(),
                browser_profiles_downgrade!(),
                memory_downgrade!(),
                turn_invocations_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", TURN_INVOCATIONS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        let kept: TestSession = migrated.load(session.id).unwrap();
        assert_eq!(
            kept.turn_totals(),
            session.turn_totals(),
            "{OLD_TURNS_ARE_MAIN}"
        );
        assert!(
            kept.subagent_turn_totals().is_empty(),
            "{OLD_TURNS_ARE_MAIN}"
        );
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let backup = Connection::open(state.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{TURN_INVOCATIONS_PREVIOUS_SCHEMA}.bak"
        )))
        .unwrap();
        assert!(
            backup
                .prepare("SELECT invocation_id FROM turn_totals")
                .is_err(),
            "{BACKUP_KEEPS_ORIGIN}"
        );
    }

    #[test]
    fn a_record_this_build_cannot_read_loads_as_none() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.insert_tool_output(RECORDED_CALL.into(), json!(ARTIFACT_NAME));
        database.save(&session, None).unwrap();
        database
            .connection
            .execute(
                "UPDATE tool_outputs SET record = ?1",
                params![UNKNOWN_OUTCOME_RECORD],
            )
            .unwrap();

        let loaded: TestSession = database.load(session.id).expect(UNREADABLE_RECORD_LOADS);

        assert!(
            loaded.tool_records().is_empty(),
            "{UNREADABLE_RECORD_LOADS}"
        );
        assert_eq!(
            loaded.tool_outputs().get(RECORDED_CALL).map(Arc::as_ref),
            Some(&json!(ARTIFACT_NAME)),
            "{UNREADABLE_RECORD_LOADS}"
        );
    }

    #[test_case(false ; "with_the_first_save_of_its_output")]
    #[test_case(true ; "amended_after_its_output_was_saved")]
    fn a_tool_call_record_is_stored_beside_its_output(amended_later: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.amend_tool_record(RECORDED_CALL, |record| {
            record.provenance = Some(Provenance::Early);
        });
        session.insert_tool_output(RECORDED_CALL.into(), json!(ARTIFACT_NAME));
        let cursor = amended_later.then(|| database.save(&session, None).unwrap());
        session.amend_tool_record(RECORDED_CALL, |record| {
            record.duration_ms = Some(RECORDED_DURATION_MS);
            record.outcome = Some(ToolOutcome::Ok);
            record.adopt(true);
        });
        database.save(&session, cursor.as_ref()).unwrap();

        let loaded: TestSession = database.load(session.id).unwrap();

        assert_eq!(
            loaded.tool_records().get(RECORDED_CALL),
            Some(&ToolCallRecord {
                duration_ms: Some(RECORDED_DURATION_MS),
                outcome: Some(ToolOutcome::Ok),
                provenance: Some(Provenance::Adopted),
                revised: true,
                ..ToolCallRecord::default()
            }),
            "{RECORD_KEPT}"
        );
        assert_eq!(
            database
                .tool_record(session.id, RECORDED_CALL)
                .unwrap()
                .as_ref(),
            loaded.tool_records().get(RECORDED_CALL)
        );
    }

    #[test]
    fn a_call_nothing_was_recorded_of_stores_no_record() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.insert_tool_output(RECORDED_CALL.into(), json!(ARTIFACT_NAME));
        database.save(&session, None).unwrap();

        let stored: Option<String> = database
            .connection
            .query_row("SELECT record FROM tool_outputs", [], |row| row.get(0))
            .unwrap();

        assert_eq!(stored, None);
        assert_eq!(
            database.tool_record(session.id, RECORDED_CALL).unwrap(),
            None
        );
        let loaded: TestSession = database.load(session.id).unwrap();
        assert!(loaded.tool_records().is_empty());
    }

    #[test_case(&[Pin::Pinned], Some(0) ; "first_pin_takes_the_first_place")]
    #[test_case(&[Pin::At(5), Pin::Pinned], Some(5) ; "pinning_again_keeps_the_place")]
    #[test_case(&[Pin::Pinned, Pin::At(-2)], Some(-2) ; "an_explicit_place_moves_it")]
    #[test_case(&[Pin::At(3), Pin::Unpinned], None ; "unpinning_drops_the_place")]
    fn set_pin_keeps_pinned_and_its_place_together(pins: &[Pin], expected: Option<i64>) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();

        for pin in pins {
            database.set_pin(session.id, *pin).unwrap();
        }

        let pinned = database
            .session_facts(None)
            .unwrap()
            .into_iter()
            .any(|facts| facts.pinned);
        let place = database
            .arrangements()
            .unwrap()
            .get(&session.id)
            .and_then(|arrangement| arrangement.pin_order);
        assert_eq!((pinned, place), (expected.is_some(), expected));
    }

    #[test]
    fn a_new_pin_goes_after_every_other() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let [first, second] = [(); 2].map(|()| {
            let session = TestSession::new(MODEL, CWD);
            database.save(&session, None).unwrap();
            session.id
        });

        database.set_pin(first, Pin::At(7)).unwrap();
        database.set_pin(second, Pin::Pinned).unwrap();

        assert_eq!(database.arrangements().unwrap()[&second].pin_order, Some(8));
    }

    #[test]
    fn archiving_twice_keeps_the_first_time_and_saves_leave_it() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database.set_archived(session.id, true).unwrap();
        database
            .connection
            .execute("UPDATE sessions SET archived_at = 1", [])
            .unwrap();

        database.set_archived(session.id, true).unwrap();
        session.set_title(RENAMED.into());
        database.save(&session, None).unwrap();

        assert_eq!(
            database.arrangements().unwrap()[&session.id].archived_at,
            Some(1)
        );
        database.set_archived(session.id, false).unwrap();
        assert!(database.arrangements().unwrap().is_empty());
        assert!(matches!(
            database.set_archived(SessionId::generate(), true),
            Err(SessionError::Storage(StorageError::NotFound(_)))
        ));
    }

    #[test]
    fn rename_writes_the_title_a_load_reads() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let lease = SessionLease::acquire(&state, session.id).unwrap();

        database.rename(&lease, RENAMED).unwrap();

        let loaded: TestSession = database.load(session.id).unwrap();
        assert_eq!(loaded.title, RENAMED);
        assert!(matches!(
            database.rename(&lease, &"t".repeat(MAX_TITLE_BYTES + 1)),
            Err(SessionError::LimitExceeded { .. })
        ));
    }

    #[test]
    fn session_title_reads_the_listed_title() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let lease = SessionLease::acquire(&state, session.id).unwrap();
        database.rename(&lease, RENAMED).unwrap();

        assert_eq!(
            database.session_title(session.id).unwrap().as_deref(),
            Some(RENAMED)
        );
        assert_eq!(database.session_title(SessionId::generate()).unwrap(), None);
    }

    #[test_case(Some(CHOSEN_NAME), Some(TITLE_NAME), Some(CHOSEN_NAME); "chosen_before_title")]
    #[test_case(None, Some(TITLE_NAME), Some(TITLE_NAME); "title")]
    #[test_case(None, None, None; "none_yet")]
    fn saved_messaging_name_prefers_the_chosen_name(
        chosen: Option<&str>,
        derived: Option<&str>,
        expected: Option<&str>,
    ) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.meta.peer_controls = Some(StoredPeerControls {
            handle: chosen.map(str::to_owned),
            derived_handle: derived.map(str::to_owned),
            ..StoredPeerControls::default()
        });
        database.save(&session, None).unwrap();

        assert_eq!(
            database
                .saved_messaging_name(session.id)
                .unwrap()
                .as_deref(),
            expected
        );
        assert_eq!(
            database
                .saved_messaging_name(SessionId::generate())
                .unwrap(),
            None
        );
    }

    #[test_case(false; "missing_root")]
    #[test_case(true; "existing_empty_root")]
    fn existing_state_open_never_initializes_missing_storage(existing_root: bool) {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join(ARTIFACT_NAME);
        if existing_root {
            fs::create_dir(&path).unwrap();
        }
        let state = StateDir::from_path(path.clone());
        assert!(
            SessionDatabase::open_existing_state(&state)
                .unwrap()
                .is_none()
        );
        assert_eq!(path.exists(), existing_root);
        if existing_root {
            assert_eq!(fs::read_dir(path).unwrap().count(), 0);
        }
    }

    #[test]
    fn schema_seventeen_preserves_background_payloads_as_hot_records() {
        const PREVIOUS_SCHEMA: i64 = 17;
        const INVOCATION: &str = "migration-invocation";
        let (_temp, state) = state_dir();
        let (_fresh_temp, fresh_state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(&format!(
                "{BACKGROUND_ARCHIVE_DOWNGRADE}{SHARED_REPOSITORIES_DOWNGRADE}"
            ))
            .unwrap();
        let payload =
            json!({"sequence": 7, "generation": 3, "events": [{"sequence": 9}]}).to_string();
        database.connection.execute("INSERT INTO background_tasks(session_id, invocation_id, payload, bytes) VALUES (?1, ?2, ?3, ?4)", params![session.id.as_bytes().as_slice(), INVOCATION, payload, payload.len() as i64]).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);
        let database = SessionDatabase::open(&state).unwrap();
        let fresh = SessionDatabase::open(&fresh_state).unwrap();
        assert_eq!(schema_objects(&database), schema_objects(&fresh));
        let (stored, archived, sequence): (String, bool, i64) = database.connection.query_row("SELECT payload, archived, last_sequence FROM background_tasks WHERE invocation_id = ?1", [INVOCATION], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap();
        assert_eq!(stored, payload);
        assert!(!archived);
        assert_eq!(sequence, 9);
        assert_eq!(database.background_watermarks(session.id).unwrap(), (3, 9));
    }

    #[test_case(json!([{"role": "user", "content": "x"}]), true; "transcript")]
    #[test_case(Value::Null, false; "null_history")]
    fn schema_thirty_eight_moves_inline_history_beside_its_record(history: Value, moved: bool) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(BACKGROUND_TRANSCRIPTS_DOWNGRADE)
            .unwrap();
        let record = checkpoint_shell_record(JobOwner::Main);
        let mut legacy = serde_json::to_value(&record).unwrap();
        legacy["history"] = history.clone();
        let legacy = legacy.to_string();
        database.connection.execute("INSERT INTO background_tasks(session_id, invocation_id, payload, bytes) VALUES (?1, ?2, ?3, ?4)", params![session.id.as_bytes().as_slice(), record.invocation_id, legacy, legacy.len() as i64]).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", BACKGROUND_TRANSCRIPTS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let database = SessionDatabase::open(&state).unwrap();

        let (stored, bytes): (String, i64) = database
            .connection
            .query_row(
                "SELECT payload, bytes FROM background_tasks WHERE invocation_id = ?1",
                [&record.invocation_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(stored, serde_json::to_string(&record).unwrap());
        assert_eq!(bytes, stored.len() as i64);
        assert_eq!(
            database
                .background_transcript(session.id, &record.invocation_id)
                .unwrap(),
            moved.then(|| history.to_string())
        );
    }

    #[test]
    fn schema_sixteen_adds_an_empty_shell_history() {
        const PREVIOUS_SCHEMA: i64 = 16;
        let (_temp, state) = state_dir();
        let (_fresh_temp, fresh_state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        database.save(&session, None).unwrap();
        database
            .connection
            .execute_batch(&format!(
                "DROP TABLE shell_executions; {BACKGROUND_ARCHIVE_DOWNGRADE}{SHARED_REPOSITORIES_DOWNGRADE}"
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);
        let database = SessionDatabase::open(&state).unwrap();
        let fresh = SessionDatabase::open(&fresh_state).unwrap();
        assert_eq!(database.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(schema_objects(&database), schema_objects(&fresh));
        let loaded: TestSession = database.load(session.id).unwrap();
        assert_eq!(loaded.messages, session.messages);
        assert!(
            database
                .shell_executions(session.id, None, MAX_SHELL_EXECUTIONS)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn historical_v1_without_schema_identity_requires_a_reset() {
        let (_temp, state_dir) = state_dir();
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(path).unwrap();
        connection
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .unwrap();

        let error = verify_current_schema(&connection).unwrap_err();

        assert!(matches!(
            error,
            SessionError::CorruptDatabaseValue {
                field: "PRAGMA application_id",
                ..
            }
        ));
    }

    #[test]
    fn foreign_version_zero_database_is_not_claimed() {
        let (_temp, state_dir) = state_dir();
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "application_id", FOREIGN_APPLICATION_ID)
            .unwrap();
        drop(connection);

        let error = SessionDatabase::open(&state_dir).err().unwrap();
        let connection = Connection::open(path).unwrap();
        let application_id: i64 = connection
            .pragma_query_value(None, "application_id", |row| row.get(0))
            .unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();

        assert!(matches!(
            error,
            SessionError::CorruptDatabaseValue {
                field: "PRAGMA application_id",
                ..
            }
        ));
        assert_eq!(application_id, FOREIGN_APPLICATION_ID);
        assert_eq!(version, 0);
    }

    #[test]
    fn populated_version_zero_database_is_not_claimed() {
        let (_temp, state_dir) = state_dir();
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .execute("CREATE TABLE foreign_data (id)", [])
            .unwrap();
        drop(connection);

        let error = SessionDatabase::open(&state_dir).err().unwrap();
        let connection = Connection::open(path).unwrap();
        let foreign_table_exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'foreign_data')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();

        assert!(matches!(
            error,
            SessionError::CorruptDatabaseValue {
                field: "sqlite_schema",
                ..
            }
        ));
        assert!(foreign_table_exists);
        assert_eq!(version, 0);
    }

    /// A database as the previous release left it: schema 1, no ledger.
    fn seed_v1_database(state_dir: &StateDir) -> SessionId {
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "page_size", PAGE_SIZE)
            .unwrap();
        connection
            .pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .unwrap();
        connection.execute_batch("VACUUM").unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection
            .execute_batch(SESSIONS_BEFORE_WORKSPACE_BINDING)
            .unwrap();
        connection
            .execute_batch(MODEL_USAGE_BEFORE_SUBSCRIPTION)
            .unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
        let id = SessionId::generate();
        connection
            .execute(
                "INSERT INTO sessions (id, format_version, title, cwd, model, created_at,\
                 updated_at, token_usage, metadata) \
                 VALUES (?1, ?2, 'kept', ?3, 'm', 1, 1, '{}', '{}')",
                params![
                    id.as_bytes().as_slice(),
                    i64::from(SESSION_VERSION),
                    MISSING_LEGACY_CWD
                ],
            )
            .unwrap();
        drop(connection);
        id
    }

    #[test_case(false; "exclusive_cutover")]
    #[test_case(true; "older_writer_must_close")]
    fn a_migration_backs_up_and_excludes_older_writers(hold_reader: bool) {
        let (_temp, dir) = state_dir();
        let path = dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let old = Connection::open(&path).unwrap();
        old.pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .unwrap();
        old.execute_batch("VACUUM").unwrap();
        old.execute_batch(&format!(
            "{SCHEMA}{USAGE_LEDGER_BEFORE_PROVIDER_ACCOUNTS}{WORKFLOW_TABLES}{WORKFLOW_EVENTS_TABLE}"
        ))
        .unwrap();
        old.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        old.pragma_update(None, "user_version", PERMISSION_PREVIOUS_SCHEMA)
            .unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.meta.structured_permission_rules = serde_json::from_value(json!([{
            "id": RuleId::generate().to_string(), "created_at": 1,
            "rule": {"subject": {"kind": "native", "owner": "workcell", "contract": "file.read.v1"},
                "executor": "native", "resources": [], "arguments": {"constraint": "unconstrained"},
                "lifetime": "conversation", "effect": "deny"}
        }]))
        .unwrap();
        insert_root_below_spaces(&old, &session);
        let mut before = raw_permission_snapshot_on(&old).unwrap();
        let backup_path = dir.path().join(BACKUPS_DIR).join(format!(
            "{SESSIONS_DB_FILE}.v{PERMISSION_PREVIOUS_SCHEMA}.bak"
        ));
        if hold_reader {
            let reader =
                shared_state_lock(&dir.path().join(SESSIONS_DB_LOCK_FILE), OWNER_FILE_MODE)
                    .unwrap();
            let error = SessionDatabase::open_state(&dir).err().unwrap();
            // A bare shared lock is a reader, not a session, so nothing can be
            // named and the message has to say which it is.
            assert!(
                matches!(
                    &error,
                    SessionError::MigrationBlocked { found, supported, holders }
                        if *found == PERMISSION_PREVIOUS_SCHEMA
                            && *supported == SCHEMA_VERSION
                            && holders == NO_NAMED_HOLDERS
                ),
                "{error}"
            );
            assert!(!backup_path.exists());
            assert_eq!(raw_permission_snapshot_on(&old).unwrap(), before);
            assert_eq!(
                old.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                    .unwrap(),
                PERMISSION_PREVIOUS_SCHEMA
            );
            session.meta.structured_permission_rules[0].rule.effect =
                StructuredPermissionEffect::Ask;
            let serialized = SerializedSession::new(&session).unwrap();
            write_below_spaces(&old, |transaction| {
                update_root(transaction, &dir, &session, &serialized, 0).unwrap();
            });
            before = raw_permission_snapshot_on(&old).unwrap();
            drop(reader);
        }
        drop(old);
        let database = SessionDatabase::open_state(&dir).unwrap();
        assert_eq!(database.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(database.raw_permission_snapshot().unwrap(), before);
        let loaded = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        assert_eq!(
            loaded.meta.structured_permission_rules,
            session.meta.structured_permission_rules
        );
        assert_eq!(loaded.meta.permission_generation, 0);
        let backup = Connection::open(&backup_path).unwrap();
        assert_eq!(
            backup
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            PERMISSION_PREVIOUS_SCHEMA
        );
        assert_eq!(raw_permission_snapshot_on(&backup).unwrap(), before);
    }

    #[test]
    fn opening_a_v1_database_migrates_it_and_keeps_its_sessions() {
        let (_temp, state_dir) = state_dir();
        let id = seed_v1_database(&state_dir);

        let database = SessionDatabase::open(&state_dir).unwrap();

        assert_eq!(database.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(database.persisted_session_ids().unwrap(), vec![id]);
        assert_eq!(database.usage_buckets(None).unwrap(), Vec::new());
        let loaded = database.load::<TestMessage, Value, Value>(id).unwrap();
        assert_eq!(
            loaded.workspace_binding(),
            Some(&StoredWorkspaceBinding::local_from_cwd(MISSING_LEGACY_CWD))
        );
    }

    /// [`SCHEMA`] is always current, so a seeded old database has to give back
    /// the column the `3 -> 4` step adds, or that step finds its own work done.
    const MODEL_USAGE_BEFORE_SUBSCRIPTION: &str =
        "ALTER TABLE model_usage DROP COLUMN subscription_cost;";

    /// A database as the ledger's first release left it: schema 2, no purpose.
    fn seed_v2_database(state_dir: &StateDir) {
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "page_size", PAGE_SIZE)
            .unwrap();
        connection
            .pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .unwrap();
        connection.execute_batch("VACUUM").unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection
            .execute_batch(SESSIONS_BEFORE_WORKSPACE_BINDING)
            .unwrap();
        connection
            .execute_batch(MODEL_USAGE_BEFORE_SUBSCRIPTION)
            .unwrap();
        connection.execute_batch(USAGE_LEDGER_TABLE_V2).unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection.pragma_update(None, "user_version", 2).unwrap();
        connection
            .execute(
                "INSERT INTO usage_ledger (bucket_start, provider, model, cwd, ephemeral, \
                 input_tokens, output_tokens, cache_creation, cache_read, cost, \
                 priced_turns, unpriced_turns) \
                 VALUES (0, 'anthropic', ?1, ?2, 0, 10, 20, 0, 0, ?3, 1, 0)",
                params![MODEL, CWD, LEDGER_COST],
            )
            .unwrap();
        drop(connection);
    }

    #[test]
    fn migrating_a_v2_ledger_attributes_its_rows_to_chat() {
        let (_temp, state_dir) = state_dir();
        seed_v2_database(&state_dir);

        let database = SessionDatabase::open(&state_dir).unwrap();
        let rows = database.usage_buckets(None).unwrap();

        assert_eq!(database.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(rows.len(), 1, "{MIGRATION_KEEPS_SPEND}");
        assert_eq!(
            rows[0].purpose,
            LedgerPurpose::Chat.storage_name(),
            "{MIGRATION_KEEPS_SPEND}"
        );
        assert_eq!(rows[0].cost, LEDGER_COST, "{MIGRATION_KEEPS_SPEND}");
        assert_eq!(rows[0].model, MODEL, "{MIGRATION_KEEPS_SPEND}");
        assert!(!rows[0].subscription, "{MIGRATION_KEEPS_SPEND}");
    }

    /// A row recorded before Caudra tracked the payer cannot say which it had.
    /// Calling it billed is what leaves every existing all-time total alone.
    #[test]
    fn migrating_a_ledger_bills_the_rows_that_predate_the_split() {
        let (_temp, state_dir) = state_dir();
        seed_v2_database(&state_dir);

        let database = SessionDatabase::open(&state_dir).unwrap();
        let lifetime = database.usage_buckets(None).unwrap();

        assert_eq!(database.stats().unwrap().schema_version, SCHEMA_VERSION);
        let billed: f64 = lifetime
            .iter()
            .filter(|row| !row.subscription)
            .map(|row| row.cost)
            .sum();
        assert_eq!(billed, LEDGER_COST, "{MIGRATION_KEEPS_SPEND}");
        assert!(
            lifetime.iter().all(|row| !row.subscription),
            "{MIGRATION_KEEPS_SPEND}"
        );
    }

    /// A database as schema 4 left it.
    fn seed_v4_database(state_dir: &StateDir) {
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "page_size", PAGE_SIZE)
            .unwrap();
        connection
            .pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .unwrap();
        connection.execute_batch("VACUUM").unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection
            .execute_batch(SESSIONS_BEFORE_WORKSPACE_BINDING)
            .unwrap();
        connection
            .execute_batch(USAGE_LEDGER_BEFORE_PROVIDER_ACCOUNTS)
            .unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection.pragma_update(None, "user_version", 4).unwrap();
        drop(connection);
    }

    /// A database as schema 5 left it.
    fn seed_v5_database(state_dir: &StateDir) {
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "page_size", PAGE_SIZE)
            .unwrap();
        connection
            .pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .unwrap();
        connection.execute_batch("VACUUM").unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection
            .execute_batch(SESSIONS_BEFORE_WORKSPACE_BINDING)
            .unwrap();
        connection
            .execute_batch(USAGE_LEDGER_BEFORE_PROVIDER_ACCOUNTS)
            .unwrap();
        connection.execute_batch(WORKFLOW_TABLES).unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection.pragma_update(None, "user_version", 5).unwrap();
        drop(connection);
    }

    /// The three payload tables as schema 9 left them: plain JSON text, with the
    /// two CHECK constraints the compressed shape cannot carry.
    const HISTORY_TABLES_BEFORE_COMPRESSION: &str = r#"
DROP TABLE subagent_history_items;
DROP TABLE tool_outputs;
DROP TABLE main_history_items;

CREATE TABLE main_history_items (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ordinal    INTEGER NOT NULL,
    payload    TEXT NOT NULL CHECK(json_valid(payload)),
    byte_count INTEGER NOT NULL CHECK(byte_count = length(CAST(payload AS BLOB))),
    PRIMARY KEY(session_id, ordinal)
) STRICT, WITHOUT ROWID;

CREATE TABLE tool_outputs (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    tool_id    TEXT NOT NULL,
    payload    TEXT NOT NULL CHECK(json_valid(payload)),
    byte_count INTEGER NOT NULL CHECK(byte_count = length(CAST(payload AS BLOB))),
    PRIMARY KEY(session_id, tool_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE subagent_history_items (
    session_id  BLOB NOT NULL,
    subagent_id TEXT NOT NULL,
    ordinal     INTEGER NOT NULL,
    payload     TEXT NOT NULL CHECK(json_valid(payload)),
    byte_count  INTEGER NOT NULL CHECK(byte_count = length(CAST(payload AS BLOB))),
    PRIMARY KEY(session_id, subagent_id, ordinal),
    FOREIGN KEY(session_id, subagent_id)
        REFERENCES subagent_streams(session_id, subagent_id)
        ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
"#;

    /// A database as the release before payload compression left it: schema 9,
    /// carrying one session whose transcript, tool output and subagent stream
    /// are all stored as text.
    fn seed_v9_database(state_dir: &StateDir) -> (SessionId, String) {
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "page_size", PAGE_SIZE)
            .unwrap();
        connection
            .pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .unwrap();
        connection.execute_batch("VACUUM").unwrap();
        connection
            .execute_batch(
                &full_schema()
                    .replace(spaces::TABLES, "")
                    .replace(crate::computers::NODE_RESTART, "")
                    .replace(computer_history::TABLES, "")
                    .replace(crate::computers::NODE_BINDINGS, "")
                    .replace(crate::computers::BOOT_PURPOSE, "")
                    .replace(crate::usage_ledger::inference::TABLES, "")
                    .replace(crate::computers::HUB_FIREWALL_PROFILES, "")
                    .replace(crate::computers::LIFECYCLES, "")
                    .replace(crate::computers::TEMPLATE_MIRRORS, "")
                    .replace(crate::computers::TABLES, "")
                    .replace(projections::COLUMNS, "")
                    .replace(crate::agents::HOLDER_SESSION, "")
                    .replace(crate::efficiency::REASONING_ESTIMATED, "")
                    .replace(crate::efficiency::TABLES, "")
                    .replace(crate::messages::CONTROL_SCHEMA, "")
                    .replace(crate::speed_samples::RESPONSES_COLUMNS, "")
                    .replace(crate::memory_placement::TABLES, "")
                    .replace(crate::memory_collections::USED_HERE, "")
                    .replace(crate::memory_collections::GENERATIONS, "")
                    .replace(crate::memory_collections::TABLES, "")
                    .replace(SPEED_SAMPLES_TABLES, "")
                    .replace(crate::project_registry::TABLES, "")
                    .replace(crate::apps::SESSION_USES_SCHEMA, "")
                    .replace(crate::apps::ACTIVITY_SCHEMA, "")
                    .replace(&HOOKS_SCHEMA.concat(), "")
                    .replace(crate::apps::TABLES, "")
                    .replace(USAGE_PLACE_COLUMNS, "")
                    .replace(LOCAL_SESSIONS_SCHEMA, "")
                    .replace(crate::remote_content::TABLE, "")
                    .replace(crate::messages::COMMISSION_ANSWER_SCHEMA, "")
                    .replace(crate::script_runs::CALL_STATE_COLUMNS, "")
                    .replace(&MAIL_REQUESTS_SCHEMA.concat(), "")
                    .replace(&MEMORY_SCHEMA.concat(), "")
                    .replace(crate::browser_profiles::TABLES, "")
                    .replace(TURN_INVOCATIONS, "")
                    .replace(crate::worktree_origins::TABLE, "")
                    .replace(&MESSAGING_SCHEMA.concat(), "")
                    .replace(SESSIONS_LISTING_INDEX, "")
                    .replace(crate::board::TABLES, "")
                    .replace(crate::commit_origins::TABLE, "")
                    .replace(CALL_AND_TURN_RECORDS, "")
                    .replace(SESSION_ARRANGEMENT_COLUMNS, "")
                    .replace(USAGE_NO_COST_ESTIMATE_COLUMNS, "")
                    .replace(crate::tool_outputs::SAVED_OUTPUTS_SCHEMA, "")
                    .replace(crate::engine_decisions::SCREENING_COLUMN, "")
                    .replace(crate::background::TRANSCRIPTS, "")
                    .replace(crate::shell_runs::HOST_COLUMN, "")
                    .replace(crate::script_runs::STORE_COLUMNS, "")
                    .replace(crate::shell_runs::TABLE, "")
                    .replace(crate::learning::TRANSCRIPTS, "")
                    .replace(crate::learning::TABLES, "")
                    .replace(crate::token_calibration::TABLE, "")
                    .replace(&provider_account_names(crate::cache_warming::TABLES), "")
                    .replace(
                        &provider_account_names(crate::provider_account_switches::TABLE_V67),
                        "",
                    )
                    .replace(
                        &provider_account_names(crate::provider_accounts::health::TABLE_V67),
                        "",
                    )
                    .replace(
                        &provider_account_names(USAGE_LEDGER_TABLE),
                        USAGE_LEDGER_BEFORE_PROVIDER_ACCOUNTS,
                    )
                    .replace(SESSION_PURPOSE_USAGE_TABLE, "")
                    .replace(crate::engine_decisions::TABLE, "")
                    .replace(crate::history_search::TABLES, "")
                    .replace(crate::goal_log::TABLES, "")
                    .replace(crate::autopilot::TABLES, "")
                    .replace(crate::memory_journal::TABLES, "")
                    .replace(AUTOMATION_MESSAGING_SCHEMA, "")
                    .replace(crate::automation::TABLES, "")
                    .replace(crate::messages::GROUP_SCHEMA, "")
                    .replace(crate::messages::SCHEMA, "")
                    .replace(crate::decision_log::SCHEMA, "")
                    .replace(crate::background::ARCHIVE_SCHEMA, "")
                    .replace(crate::shell_history::TABLES, "")
                    .replace(JOB_OWNER_CHECKPOINTS_TABLE, "")
                    .replace(crate::background::TABLES, ""),
            )
            .unwrap();
        connection
            .execute_batch(concat!(workflow_tables!(), workflow_events_table!()))
            .unwrap();
        connection
            .execute_batch(HISTORY_TABLES_BEFORE_COMPRESSION)
            .unwrap();

        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        session.insert_tool_output(SMALL_OUTPUT_ID.into(), json!(ARTIFACT_NAME));
        session.set_subagent_messages(
            HISTORY_STREAM.into(),
            vec![TestMessage(ARTIFACT_NAME.into())],
        );
        insert_root_below_spaces(&connection, &session);

        let payload = serde_json::to_string(&TestMessage(ARTIFACT_NAME.into())).unwrap();
        let id = session.id.as_bytes();
        connection
            .execute(
                "INSERT INTO main_history_items (session_id, ordinal, payload, byte_count) \
                 VALUES (?1, 0, ?2, length(CAST(?2 AS BLOB)))",
                params![id.as_slice(), payload],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO tool_outputs (session_id, tool_id, payload, byte_count) \
                 VALUES (?1, ?2, ?3, length(CAST(?3 AS BLOB)))",
                params![id.as_slice(), SMALL_OUTPUT_ID, payload],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO subagent_streams (session_id, subagent_id, task_spec) \
                 VALUES (?1, ?2, NULL)",
                params![id.as_slice(), HISTORY_STREAM],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO subagent_history_items \
                 (session_id, subagent_id, ordinal, payload, byte_count) \
                 VALUES (?1, ?2, 0, ?3, length(CAST(?3 AS BLOB)))",
                params![id.as_slice(), HISTORY_STREAM, payload],
            )
            .unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection
            .pragma_update(None, "user_version", COMPRESSION_PREVIOUS_SCHEMA)
            .unwrap();
        drop(connection);
        (session.id, payload)
    }

    /// The `subagents` table as schema 10 left it, without the two columns
    /// naming what a task's own requests carried.
    const SUBAGENTS_BEFORE_REQUEST_COLUMNS: &str = r#"
DROP TABLE subagents;

CREATE TABLE subagents (
    session_id         BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ordinal            INTEGER NOT NULL,
    tool_use_id        TEXT NOT NULL,
    parent_tool_use_id TEXT,
    root_tool_use_id   TEXT,
    name               TEXT NOT NULL,
    model              TEXT,
    outcome            TEXT CHECK(outcome IS NULL OR outcome IN ('unknown', 'done', 'killed', 'error')),
    PRIMARY KEY(session_id, ordinal),
    UNIQUE(session_id, tool_use_id)
) STRICT, WITHOUT ROWID;
"#;

    /// A database as the release before the request columns left it: schema 10,
    /// carrying one session with a task that recorded no level of its own.
    fn seed_v10_database(state_dir: &StateDir) -> SessionId {
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .unwrap();
        connection.execute_batch("VACUUM").unwrap();
        connection
            .execute_batch(
                &full_schema()
                    .replace(spaces::TABLES, "")
                    .replace(crate::computers::NODE_RESTART, "")
                    .replace(computer_history::TABLES, "")
                    .replace(crate::computers::NODE_BINDINGS, "")
                    .replace(crate::computers::BOOT_PURPOSE, "")
                    .replace(crate::usage_ledger::inference::TABLES, "")
                    .replace(crate::computers::HUB_FIREWALL_PROFILES, "")
                    .replace(crate::computers::LIFECYCLES, "")
                    .replace(crate::computers::TEMPLATE_MIRRORS, "")
                    .replace(crate::computers::TABLES, "")
                    .replace(projections::COLUMNS, "")
                    .replace(crate::agents::HOLDER_SESSION, "")
                    .replace(crate::efficiency::REASONING_ESTIMATED, "")
                    .replace(crate::efficiency::TABLES, "")
                    .replace(crate::messages::CONTROL_SCHEMA, "")
                    .replace(crate::speed_samples::RESPONSES_COLUMNS, "")
                    .replace(crate::memory_placement::TABLES, "")
                    .replace(crate::memory_collections::USED_HERE, "")
                    .replace(crate::memory_collections::GENERATIONS, "")
                    .replace(crate::memory_collections::TABLES, "")
                    .replace(SPEED_SAMPLES_TABLES, "")
                    .replace(crate::project_registry::TABLES, "")
                    .replace(crate::apps::SESSION_USES_SCHEMA, "")
                    .replace(crate::apps::ACTIVITY_SCHEMA, "")
                    .replace(&HOOKS_SCHEMA.concat(), "")
                    .replace(crate::apps::TABLES, "")
                    .replace(USAGE_PLACE_COLUMNS, "")
                    .replace(LOCAL_SESSIONS_SCHEMA, "")
                    .replace(crate::remote_content::TABLE, "")
                    .replace(crate::messages::COMMISSION_ANSWER_SCHEMA, "")
                    .replace(crate::script_runs::CALL_STATE_COLUMNS, "")
                    .replace(&MAIL_REQUESTS_SCHEMA.concat(), "")
                    .replace(&MEMORY_SCHEMA.concat(), "")
                    .replace(crate::browser_profiles::TABLES, "")
                    .replace(TURN_INVOCATIONS, "")
                    .replace(crate::worktree_origins::TABLE, "")
                    .replace(&MESSAGING_SCHEMA.concat(), "")
                    .replace(SESSIONS_LISTING_INDEX, "")
                    .replace(crate::board::TABLES, "")
                    .replace(crate::commit_origins::TABLE, "")
                    .replace(CALL_AND_TURN_RECORDS, "")
                    .replace(SESSION_ARRANGEMENT_COLUMNS, "")
                    .replace(USAGE_NO_COST_ESTIMATE_COLUMNS, "")
                    .replace(crate::tool_outputs::SAVED_OUTPUTS_SCHEMA, "")
                    .replace(crate::engine_decisions::SCREENING_COLUMN, "")
                    .replace(crate::background::TRANSCRIPTS, "")
                    .replace(crate::shell_runs::HOST_COLUMN, "")
                    .replace(crate::script_runs::STORE_COLUMNS, "")
                    .replace(crate::shell_runs::TABLE, "")
                    .replace(crate::learning::TRANSCRIPTS, "")
                    .replace(crate::learning::TABLES, "")
                    .replace(crate::token_calibration::TABLE, "")
                    .replace(&provider_account_names(crate::cache_warming::TABLES), "")
                    .replace(
                        &provider_account_names(crate::provider_account_switches::TABLE_V67),
                        "",
                    )
                    .replace(
                        &provider_account_names(crate::provider_accounts::health::TABLE_V67),
                        "",
                    )
                    .replace(
                        &provider_account_names(USAGE_LEDGER_TABLE),
                        USAGE_LEDGER_BEFORE_PROVIDER_ACCOUNTS,
                    )
                    .replace(SESSION_PURPOSE_USAGE_TABLE, "")
                    .replace(crate::engine_decisions::TABLE, "")
                    .replace(crate::history_search::TABLES, "")
                    .replace(crate::goal_log::TABLES, "")
                    .replace(crate::autopilot::TABLES, "")
                    .replace(crate::memory_journal::TABLES, "")
                    .replace(AUTOMATION_MESSAGING_SCHEMA, "")
                    .replace(crate::automation::TABLES, "")
                    .replace(crate::messages::GROUP_SCHEMA, "")
                    .replace(crate::messages::SCHEMA, "")
                    .replace(crate::decision_log::SCHEMA, "")
                    .replace(crate::background::ARCHIVE_SCHEMA, "")
                    .replace(crate::shell_history::TABLES, "")
                    .replace(JOB_OWNER_CHECKPOINTS_TABLE, "")
                    .replace(crate::background::TABLES, ""),
            )
            .unwrap();
        connection
            .execute_batch(concat!(workflow_tables!(), workflow_events_table!()))
            .unwrap();
        connection
            .execute_batch(SUBAGENTS_BEFORE_REQUEST_COLUMNS)
            .unwrap();

        let session = TestSession::new(MODEL, CWD);
        insert_root_below_spaces(&connection, &session);
        connection
            .execute(
                "INSERT INTO subagents (\
                     session_id, ordinal, tool_use_id, parent_tool_use_id, root_tool_use_id, name,\
                     model, outcome\
                 ) VALUES (?1, 0, ?2, ?2, ?2, ?3, ?4, 'done')",
                params![
                    session.id.as_bytes().as_slice(),
                    SMALL_OUTPUT_ID,
                    ARTIFACT_NAME,
                    MODEL
                ],
            )
            .unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection
            .pragma_update(None, "user_version", REQUEST_COLUMNS_PREVIOUS_SCHEMA)
            .unwrap();
        drop(connection);
        session.id
    }

    /// The columns are added by rebuilding the table, so what matters is that
    /// the rows it already held come across and read as a task that recorded
    /// nothing about its requests.
    #[test]
    fn migrating_a_v10_database_keeps_its_subagents() {
        let (_migrated_temp, migrated_dir) = state_dir();
        let (_fresh_temp, fresh_dir) = state_dir();
        let id = seed_v10_database(&migrated_dir);

        let migrated = SessionDatabase::open(&migrated_dir).unwrap();
        let fresh = SessionDatabase::open(&fresh_dir).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let loaded = migrated.load::<TestMessage, Value, Value>(id).unwrap();
        assert_eq!(
            loaded.subagents(),
            [StoredSubagent {
                tool_use_id: SMALL_OUTPUT_ID.into(),
                parent_tool_use_id: Some(SMALL_OUTPUT_ID.into()),
                root_tool_use_id: Some(SMALL_OUTPUT_ID.into()),
                name: ARTIFACT_NAME.into(),
                model: Some(MODEL.into()),
                thinking: None,
                fast: false,
                outcome: StoredSubagentOutcome::Done,
            }],
            "{MIGRATION_KEEPS_SUBAGENTS}"
        );
    }

    /// A task that recorded a level sits beside one that recorded none, so the
    /// nullable column and the flag's default are both read back.
    #[test]
    fn subagent_request_settings_round_trip() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let bare = StoredSubagent {
            thinking: None,
            fast: false,
            ..stored_subagent("bare", StoredSubagentOutcome::Done)
        };
        let subagents = vec![
            stored_subagent("levelled", StoredSubagentOutcome::Done),
            bare,
        ];
        session.set_subagents(subagents.clone());

        database.save(&session, None).unwrap();

        let loaded = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        assert_eq!(loaded.subagents(), subagents);
    }

    fn stored_payload(database: &SessionDatabase, sql: &str) -> Vec<u8> {
        database
            .connection
            .query_row(sql, [], |row| row.get::<_, Vec<u8>>(0))
            .unwrap()
    }

    #[test]
    fn migrating_a_v9_database_compresses_its_payloads() {
        let (_migrated_temp, migrated_dir) = state_dir();
        let (_fresh_temp, fresh_dir) = state_dir();
        let (id, payload) = seed_v9_database(&migrated_dir);

        let migrated = SessionDatabase::open(&migrated_dir).unwrap();
        let fresh = SessionDatabase::open(&fresh_dir).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        for sql in [
            "SELECT payload FROM main_history_items",
            "SELECT payload FROM tool_outputs",
            "SELECT payload FROM subagent_history_items",
        ] {
            let stored = stored_payload(&migrated, sql);
            assert_ne!(stored, payload.as_bytes(), "{PAYLOAD_STORED_COMPRESSED}");
            assert_eq!(
                decompress_payload(&stored, "payload").unwrap(),
                payload,
                "{MIGRATION_KEEPS_TRANSCRIPTS}"
            );
        }
        let byte_count: i64 = migrated
            .connection
            .query_row("SELECT byte_count FROM main_history_items", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            byte_count,
            payload.len() as i64,
            "{BYTE_COUNT_IS_UNCOMPRESSED}"
        );
        let loaded = migrated.load::<TestMessage, Value, Value>(id).unwrap();
        assert_eq!(
            loaded.messages(),
            &[TestMessage(ARTIFACT_NAME.into())],
            "{MIGRATION_KEEPS_TRANSCRIPTS}"
        );
        // The visitor opens with the session metadata, so only the rows equal to
        // the seeded payload are the transcript ones this migration moved.
        let mut payload_rows = 0;
        migrated
            .visit_payload_json(id, |text| {
                if text == payload {
                    payload_rows += 1;
                }
            })
            .unwrap();
        assert_eq!(
            payload_rows,
            COMPRESSED_PAYLOAD_TABLES.len(),
            "{MIGRATION_KEEPS_TRANSCRIPTS}"
        );
    }

    #[test]
    fn a_migration_reclaims_the_pages_its_rewrite_freed() {
        let (_temp, state) = state_dir();
        seed_v9_database(&state);

        let migrated = SessionDatabase::open(&state).unwrap();

        assert_eq!(
            migrated.freelist_pages().unwrap(),
            0,
            "{MIGRATION_RECLAIMS_FREELIST}"
        );
    }

    #[test]
    fn legacy_zstd_payload_fixture_decodes() {
        assert_eq!(
            decompress_payload(LEGACY_ZSTD_FRAME, LEGACY_PAYLOAD_FIELD).unwrap(),
            LEGACY_ZSTD_PAYLOAD
        );
        assert_eq!(
            zstd::bulk::decompress(LEGACY_ZSTD_FRAME, MAX_PAYLOAD_BYTES).unwrap(),
            LEGACY_ZSTD_PAYLOAD.as_bytes()
        );
    }

    #[test]
    fn a_legacy_zstd_tool_output_is_still_loadable() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let output = serde_json::from_str(LEGACY_ZSTD_PAYLOAD).unwrap();
        session.insert_tool_output(SMALL_OUTPUT_ID.into(), output);
        database.save(&session, None).unwrap();
        database
            .connection
            .execute(
                "UPDATE tool_outputs SET payload = ?1",
                params![LEGACY_ZSTD_FRAME],
            )
            .unwrap();
        let loaded = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        assert_eq!(loaded.tool_outputs(), session.tool_outputs());
    }

    #[test]
    fn a_tool_output_this_build_cannot_read_is_left_out_of_the_load() {
        const READABLE_ID: &str = "readable";
        const RETIRED_ID: &str = "retired";
        const ADDED_ID: &str = "added";
        const READABLE_VALUE: u64 = 7;
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        enum KnownOutput {
            Known(u64),
        }
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.insert_tool_output(READABLE_ID.into(), json!({ "Known": READABLE_VALUE }));
        session.insert_tool_output(RETIRED_ID.into(), json!({ "Retired": {} }));
        database.save(&session, None).unwrap();

        let (mut loaded, cursor) = database
            .load_with_cursor::<TestMessage, Value, KnownOutput>(session.id)
            .unwrap();

        let outputs: Vec<(&str, &KnownOutput)> = loaded
            .tool_outputs()
            .iter()
            .map(|(id, output)| (id.as_str(), output.as_ref()))
            .collect();
        assert_eq!(
            outputs,
            [(READABLE_ID, &KnownOutput::Known(READABLE_VALUE))]
        );
        assert_eq!(loaded.unreadable_tool_outputs(), [RETIRED_ID]);

        loaded.insert_tool_output(ADDED_ID.into(), KnownOutput::Known(READABLE_VALUE));
        database.save(&loaded, Some(&cursor)).unwrap();
        let resaved = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        let mut ids: Vec<&str> = resaved.tool_outputs().keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(ids, [ADDED_ID, READABLE_ID]);
    }

    #[test]
    fn a_shown_load_reads_the_conversation_and_only_the_shown_calls_outputs() {
        const SHOWN: &str = "batch";
        const SHOWN_CHILDREN: [&str; 2] = ["batch:0", "batch:12"];
        const UNSHOWN: [&str; 3] = ["batched", "batch;", "other"];
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        for message in messages(&[CALL_A, CALL_B]) {
            session.push_message(message);
        }
        for id in [SHOWN].iter().chain(&SHOWN_CHILDREN).chain(&UNSHOWN) {
            session.insert_tool_output((*id).into(), json!({ "output": id }));
        }
        session.set_subagent_messages(CALL_B.into(), messages(&["child"]));
        database.save(&session, None).unwrap();

        let loaded = database
            .load_shown::<TestMessage, Value, Value>(session.id, |loaded| {
                assert_eq!(loaded.messages(), session.messages());
                vec![SHOWN.into()]
            })
            .unwrap();

        let mut ids: Vec<&str> = loaded.tool_outputs().keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(ids, [SHOWN, SHOWN_CHILDREN[0], SHOWN_CHILDREN[1]]);
        assert_eq!(loaded.messages(), session.messages());
        assert!(loaded.subagent_messages()[CALL_B].is_empty());
    }

    #[test_case(&[]; "nothing read in")]
    #[test_case(&["batch"]; "the shown call read in")]
    #[test_case(&["batched", "other"]; "only unshown calls read in")]
    #[test_case(&["batch", "batch:3", "batched", "batch;", "other"]; "everything read in")]
    fn a_projecting_load_shows_what_a_shown_load_reads(read_in: &[&str]) {
        const SHOWN: [&str; 2] = ["batch", "missing"];
        const STORED: [&str; 6] = ["batch", "batch:0", "batch:12", "batched", "batch;", "other"];
        const RETIRED: &str = "batch:3";
        const SHOWN_AS_LOADED: &str = "a projecting load shows what a shown load reads";
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        enum KnownOutput {
            Known(String),
        }
        type KnownSession = Session<TestMessage, Value, KnownOutput>;
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        for message in messages(&[CALL_A]) {
            session.push_message(message);
        }
        for id in STORED {
            session.insert_tool_output(id.into(), json!({ "Known": id }));
        }
        session.insert_tool_output(RETIRED.into(), json!({ "Retired": {} }));
        for id in STORED.into_iter().chain([RETIRED]) {
            session.amend_tool_record(id, |record| record.duration_ms = Some(id.len() as u64));
        }
        database.save(&session, None).unwrap();
        let shown = |_: &KnownSession| SHOWN.map(String::from).to_vec();
        let expected = database
            .load_shown::<TestMessage, Value, KnownOutput>(session.id, shown)
            .unwrap();

        let retry = SessionOpenRetry::new(session.id, &|_| unreachable!(), &|| false);
        let wanted = |_: &KnownSession, _: &HashMap<String, StreamFacts>| ProjectedRows {
            rows: SessionRows {
                calls: read_in.iter().map(|id| (*id).to_owned()).collect(),
                streams: Vec::new(),
            },
            projected: Vec::new(),
        };
        let (_, shown) = database
            .load_projecting_shown_for_session::<TestMessage, Value, KnownOutput, StreamFacts>(
                session.id, &retry, wanted, shown,
            )
            .unwrap();

        assert_eq!(
            shown.outputs.iter().collect::<BTreeMap<_, _>>(),
            expected.tool_outputs().iter().collect::<BTreeMap<_, _>>(),
            "{SHOWN_AS_LOADED}"
        );
        assert_eq!(
            shown.records.iter().collect::<BTreeMap<_, _>>(),
            expected.tool_records().iter().collect::<BTreeMap<_, _>>(),
            "{SHOWN_AS_LOADED}"
        );
        assert!(!shown.outputs.contains_key(RETIRED));
        assert!(shown.records.contains_key(RETIRED));
    }

    #[test_case(""; "empty")]
    #[test_case(LEGACY_ZSTD_PAYLOAD; "json_with_unicode_and_escapes")]
    fn current_zstd_payload_roundtrips(payload: &str) {
        let stored = compress_payload(payload).unwrap();
        assert_eq!(
            decompress_payload(&stored, LEGACY_PAYLOAD_FIELD).unwrap(),
            payload
        );
    }

    #[test]
    fn a_payload_that_decodes_past_the_cap_is_refused() {
        let stored = zstd::bulk::compress(
            &vec![b' '; MAX_DECOMPRESSED_PAYLOAD_BYTES + 1],
            PAYLOAD_COMPRESSION_LEVEL,
        )
        .unwrap();

        let error = decompress_payload(&stored, LEGACY_PAYLOAD_FIELD).unwrap_err();

        assert!(
            matches!(
                &error,
                SessionError::CorruptDatabaseValue { reason, .. }
                    if reason.starts_with(PAYLOAD_DECOMPRESSION_FAILED)
            ),
            "{error:?}"
        );
    }

    #[test_case(&[0; 8]; "invalid_magic")]
    #[test_case(&LEGACY_ZSTD_FRAME[..LEGACY_ZSTD_FRAME.len() - 1]; "truncated_frame")]
    fn corrupt_zstd_payload_keeps_the_field_and_error_kind(stored: &[u8]) {
        let error = decompress_payload(stored, LEGACY_PAYLOAD_FIELD).unwrap_err();
        assert!(
            matches!(
                &error,
                SessionError::CorruptDatabaseValue { field, reason }
                    if *field == LEGACY_PAYLOAD_FIELD
                        && reason.starts_with(PAYLOAD_DECOMPRESSION_FAILED)
            ),
            "{error}"
        );
    }

    #[test]
    fn zstd_payload_with_invalid_utf8_is_a_named_error() {
        let stored = zstd::bulk::compress(&[0xff], PAYLOAD_COMPRESSION_LEVEL).unwrap();
        let error = decompress_payload(&stored, LEGACY_PAYLOAD_FIELD).unwrap_err();
        assert!(matches!(
            error,
            SessionError::CorruptDatabaseValue {
                field: LEGACY_PAYLOAD_FIELD,
                ..
            }
        ));
    }

    #[test]
    fn a_saved_payload_is_stored_compressed_with_its_uncompressed_byte_count() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let text = high_entropy_text(1, VACUUM_ROW_BYTES);
        session.insert_tool_output(SMALL_OUTPUT_ID.into(), json!({"text": text}));
        database.save(&session, None).unwrap();

        let (stored, byte_count): (Vec<u8>, i64) = database
            .connection
            .query_row("SELECT payload, byte_count FROM tool_outputs", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();

        let decoded = decompress_payload(&stored, "payload").unwrap();
        assert!(stored.len() < decoded.len(), "{PAYLOAD_STORED_COMPRESSED}");
        assert_eq!(
            byte_count,
            decoded.len() as i64,
            "{BYTE_COUNT_IS_UNCOMPRESSED}"
        );
        let loaded = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        assert_eq!(loaded.tool_outputs(), session.tool_outputs());
    }

    #[test]
    fn a_corrupt_compressed_payload_is_a_named_error() {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.push_message(TestMessage(ARTIFACT_NAME.into()));
        database.save(&session, None).unwrap();
        database
            .connection
            .execute(
                "UPDATE main_history_items SET payload = ?1",
                params![vec![0_u8; size_of::<u64>()]],
            )
            .unwrap();

        let error = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap_err();

        assert!(
            matches!(
                &error,
                SessionError::CorruptDatabaseValue { reason, .. }
                    if reason.contains(PAYLOAD_DECOMPRESSION_FAILED)
            ),
            "{error}"
        );
    }

    const BLOCKED_NAMES_SESSIONS: &str =
        "a blocked migration must name the open sessions holding it up";

    #[test]
    fn a_database_an_older_caudra_still_uses_has_no_spaces() {
        let (_temp, state) = state_dir();
        let older = SessionDatabase::open_state(&state).unwrap().connection;
        older.execute_batch(spaces_downgrade!()).unwrap();
        older
            .pragma_update(None, "user_version", COMPUTER_HISTORY_VERSION)
            .unwrap();
        drop(older);
        let lease = SessionLease::acquire(&state, SessionId::generate()).unwrap();

        assert!(SessionDatabase::open_with_spaces(&state).unwrap().is_none());

        drop(lease);
        assert!(SessionDatabase::open_with_spaces(&state).unwrap().is_some());
    }

    #[test]
    fn a_blocked_migration_names_the_open_sessions_by_id_and_title() {
        let (_temp, state) = state_dir();
        let title = "x".repeat(MAX_HOLDER_TITLE_BYTES * 2);
        let id = {
            let mut database = SessionDatabase::open(&state).unwrap();
            let mut session = TestSession::new(MODEL, CWD);
            session.title = title.clone();
            database.save(&session, None).unwrap();
            session.id
        };
        // Only the version decides whether an open is a cutover, so winding it
        // back is enough to make the next one try to migrate.
        let stale = Connection::open(state.path().join(SESSIONS_DB_FILE)).unwrap();
        stale
            .pragma_update(None, "user_version", COMPRESSION_PREVIOUS_SCHEMA)
            .unwrap();
        drop(stale);
        // The lease is what an open session holds; the shared migration lock it
        // takes alongside is what the upgrade then cannot convert.
        let _lease = SessionLease::acquire(&state, id).unwrap();

        let error = SessionDatabase::open_state(&state).err().unwrap();

        let SessionError::MigrationBlocked {
            found,
            supported,
            holders,
        } = &error
        else {
            panic!("{BLOCKED_NAMES_SESSIONS}: {error}");
        };
        assert_eq!(*found, COMPRESSION_PREVIOUS_SCHEMA);
        assert_eq!(*supported, SCHEMA_VERSION);
        assert!(
            holders.contains(&id.to_string()),
            "{BLOCKED_NAMES_SESSIONS}"
        );
        assert!(
            holders.contains(&format!(
                "{}{TITLE_ELLIPSIS}",
                &title[..MAX_HOLDER_TITLE_BYTES]
            )),
            "{BLOCKED_NAMES_SESSIONS}: {holders}"
        );
        let mut lines = holders.lines().skip(1);
        let header: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
        assert_eq!(
            header,
            [PID_HEADER, SESSION_HEADER, PROJECT_HEADER, TITLE_HEADER],
            "{holders}"
        );
        #[cfg(unix)]
        assert_eq!(
            lines
                .next()
                .unwrap()
                .split_whitespace()
                .take(3)
                .collect::<Vec<_>>(),
            [process::id().to_string(), id.to_string(), CWD.to_owned()],
            "{BLOCKED_NAMES_SESSIONS}: {holders}"
        );
    }

    const HOLDER_TABLE_MIXED: &str = "close these open sessions and start again:\n  \
        PID    SESSION                 PROJECT             TITLE\n  \
        48213  CgBUSiTqJofeMJp54oyev   ~/workspace/caudra  Tango reply request\n  \
        -      3vQp9uWmXkT7cZbN1aLdFe  -                   <untitled>";
    const HOLDER_TABLE_EMPTY_TITLE: &str = "close these open sessions and start again:\n  \
        PID  SESSION                PROJECT                  TITLE\n  \
        7    CgBUSiTqJofeMJp54oyev  /srv/a-much-longer-path";

    #[test_case(
        &[
            ["48213", "CgBUSiTqJofeMJp54oyev", "~/workspace/caudra", "Tango reply request"],
            [UNKNOWN_PID, "3vQp9uWmXkT7cZbN1aLdFe", UNKNOWN_PROJECT, UNKNOWN_SESSION_TITLE],
        ],
        HOLDER_TABLE_MIXED ;
        "known_and_unknown_pids"
    )]
    #[test_case(
        &[["7", "CgBUSiTqJofeMJp54oyev", "/srv/a-much-longer-path", ""]],
        HOLDER_TABLE_EMPTY_TITLE ;
        "empty_title_leaves_no_trailing_space"
    )]
    fn holder_table_aligns_every_column_but_the_title(rows: &[[&str; 4]], expected: &str) {
        let rows: Vec<[String; 4]> = rows.iter().map(|row| row.map(str::to_owned)).collect();

        let table = holder_table(&rows);

        assert_eq!(table, expected);
        assert!(table.lines().all(|line| line == line.trim_end()), "{table}");
    }

    #[test]
    fn open_sessions_name_a_running_server_by_pid() {
        let (_temp, state_dir) = state_dir();
        let _server = try_serve_lock(&state_dir).unwrap().unwrap();

        assert_eq!(
            describe_open_sessions(&state_dir),
            format!("{STOP_SERVER} (PID {}) {START_AGAIN}", process::id())
        );
    }

    #[cfg(unix)]
    const HOME: &str = "/home/someone";

    #[test_case("/home/someone/workspace/caudra", Some(HOME), "~/workspace/caudra" ; "inside_home")]
    #[test_case("/home/someone", Some(HOME), "~" ; "home_itself")]
    #[test_case("/home/someone-else/caudra", Some(HOME), "/home/someone-else/caudra" ; "sibling_sharing_a_prefix")]
    #[test_case("/srv/caudra", Some(HOME), "/srv/caudra" ; "outside_home")]
    #[test_case("/home/someone/caudra", None, "/home/someone/caudra" ; "no_home")]
    #[cfg(unix)]
    fn home_relative_spells_the_home_directory_as_a_tilde(
        cwd: &str,
        home: Option<&str>,
        expected: &str,
    ) {
        assert_eq!(home_relative(cwd.to_owned(), home.map(Path::new)), expected);
    }

    pub(super) fn schema_objects(
        database: &SessionDatabase,
    ) -> Vec<(String, String, Option<String>)> {
        let mut statement = database
            .connection
            .prepare(
                "SELECT type, name, sql FROM sqlite_schema \
                 WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
            )
            .unwrap();
        statement
            .query_map([], |row| {
                let kind = row.get(0)?;
                let name: String = row.get(1)?;
                let sql = if name == "sessions" {
                    Some("<current sessions schema>".to_owned())
                } else {
                    row.get(2)?
                };
                Ok((kind, name, sql))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn migrating_a_v4_database_yields_the_fresh_schema() {
        let (_migrated_temp, migrated_dir) = state_dir();
        let (_fresh_temp, fresh_dir) = state_dir();
        seed_v4_database(&migrated_dir);

        let migrated = SessionDatabase::open(&migrated_dir).unwrap();
        let fresh = SessionDatabase::open(&fresh_dir).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn migrating_a_v5_database_yields_the_fresh_schema() {
        let (_migrated_temp, migrated_dir) = state_dir();
        let (_fresh_temp, fresh_dir) = state_dir();
        seed_v5_database(&migrated_dir);

        let migrated = SessionDatabase::open(&migrated_dir).unwrap();
        let fresh = SessionDatabase::open(&fresh_dir).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        assert!(
            schema_objects(&migrated)
                .iter()
                .any(|(_, name, _)| name == TOOL_LEDGER_TABLE_NAME),
            "{MIGRATED_MATCHES_FRESH}"
        );
    }

    #[test]
    fn migrating_leaves_the_original_readable_at_its_own_version() {
        let (_temp, state_dir) = state_dir();
        let id = seed_v1_database(&state_dir);

        SessionDatabase::open(&state_dir).unwrap();

        let backup = state_dir
            .path()
            .join(BACKUPS_DIR)
            .join(format!("{SESSIONS_DB_FILE}.v1.bak"));
        let connection = Connection::open(&backup).unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let title: String = connection
            .query_row(
                "SELECT title FROM sessions WHERE id = ?1",
                params![id.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(version, 1, "{BACKUP_KEEPS_ORIGIN}");
        assert_eq!(title, "kept", "{BACKUP_KEEPS_ORIGIN}");
    }

    #[test]
    fn a_failed_migration_step_leaves_the_version_it_started_from() {
        let (_temp, state_dir) = state_dir();
        seed_v1_database(&state_dir);
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(USAGE_LEDGER_TABLE).unwrap();
        drop(connection);

        let error = SessionDatabase::open(&state_dir).err().unwrap();

        let connection = Connection::open(&path).unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert!(matches!(error, SessionError::Sqlite(_)), "{error}");
        assert_eq!(version, 1, "{PARTIAL_MIGRATION}");
    }

    #[test]
    fn a_foreign_database_is_not_migrated() {
        let (_temp, state_dir) = state_dir();
        seed_v1_database(&state_dir);
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID + 1)
            .unwrap();
        drop(connection);

        let error = SessionDatabase::open(&state_dir).err().unwrap();

        assert!(matches!(
            error,
            SessionError::CorruptDatabaseValue {
                field: "PRAGMA application_id",
                ..
            }
        ));
    }

    #[test_case(OLDER_SCHEMA_VERSION; "older")]
    #[test_case(NEWER_SCHEMA_VERSION; "newer")]
    fn noncurrent_schema_requires_a_reset(version: i64) {
        let (_temp, state_dir) = state_dir();
        let path = state_dir.path().join(SESSIONS_DB_FILE);
        create_owner_only(&path).unwrap();
        let connection = Connection::open(path).unwrap();
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(connection);

        let error = SessionDatabase::open(&state_dir).err().unwrap();

        assert!(matches!(
            error,
            SessionError::UnsupportedSchemaVersion {
                found,
                supported: SCHEMA_VERSION
            } if found == version
        ));
    }

    #[test]
    fn mark_opened_records_activity_without_touching_versions() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = session_with_outputs();
        let cursor = database.save(&session, None).unwrap();
        let before = database.session_facts(None).unwrap();
        assert!(before[0].last_opened_at.is_none());

        database.mark_opened(session.id).unwrap();

        let after = database.session_facts(None).unwrap();
        assert!(after[0].last_opened_at.is_some());
        assert_eq!(after[0].updated_at, before[0].updated_at);
        assert_eq!(
            database.write_version(session.id).unwrap(),
            Some(cursor.write_version()),
            "{VERSION_UNCHANGED}"
        );
        session.set_title("still writable".into());
        database.save(&session, Some(&cursor)).unwrap();
    }

    #[test_case(session_dir, false; "deletion_removes_scripts")]
    #[test_case(session_dir, true; "trim_keeps_scripts")]
    #[test_case(session_secrets_dir, false; "deletion_removes_secrets")]
    #[test_case(session_secrets_dir, true; "trim_keeps_secrets")]
    fn session_owned_cleanup_is_deletion_only(
        directory: fn(&StateDir, SessionId) -> PathBuf,
        trim: bool,
    ) {
        let (_temp, state) = state_dir();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let directory = directory(&state, session.id);
        state.ensure_subdir(&directory).unwrap();
        let script = directory.join(ARTIFACT_NAME);
        fs::write(&script, CHANGE_RECORD_DATA).unwrap();
        let sibling = directory.parent().unwrap().join(ARTIFACT_NAME);
        fs::write(&sibling, CHANGE_RECORD_DATA).unwrap();
        if trim {
            let lease = SessionLease::acquire(&state, session.id).unwrap();
            database.trim(&lease).unwrap();
        } else {
            database.delete(session.id, None).unwrap();
        }
        drop(database);
        let mut reopened = SessionDatabase::open_state(&state).unwrap();
        reopened.process_cleanup_jobs().unwrap();
        assert_eq!(directory.exists(), trim);
        assert_eq!(script.exists(), trim);
        assert!(sibling.exists());
        if trim {
            assert_eq!(fs::read(script).unwrap(), CHANGE_RECORD_DATA);
        }
    }

    #[test]
    fn trim_keeps_transcript_and_small_outputs_and_removes_artifacts() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = session_with_outputs();
        let cursor = database.save(&session, None).unwrap();
        let paths = seed_artifacts(&state_dir, session.id);
        let stores = held_stores(&[session.id.legacy_base58()]);
        database.change_stores = Some(stores.clone());
        let lease = SessionLease::acquire(&state_dir, session.id).unwrap();

        let report = database.trim(&lease).unwrap();

        assert_eq!(report.tool_output_rows, 1, "{TRIM_DROPS_LARGE}");
        assert!(report.tool_output_row_bytes > 0);
        assert!(report.artifact_bytes > 0);
        assert!(
            paths.iter().all(|path| !path.exists()),
            "{ARTIFACTS_REMOVED}"
        );
        for key in CHANGE_STORE_KEYS {
            assert!(stores.store(key).holders.is_empty(), "{RELEASED}");
        }
        let loaded = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        assert_eq!(loaded.messages(), session.messages());
        assert!(
            loaded.tool_outputs().contains_key(SMALL_OUTPUT_ID),
            "{TRIM_KEEPS_SMALL}"
        );
        assert!(
            !loaded.tool_outputs().contains_key(LARGE_OUTPUT_ID),
            "{TRIM_DROPS_LARGE}"
        );
        let facts = database.session_facts(None).unwrap();
        assert!(facts[0].is_trimmed());
        assert_eq!(database.stats().unwrap().trimmed_count, 1);
        assert_ne!(
            database.write_version(session.id).unwrap(),
            Some(cursor.write_version())
        );
        let jobs: i64 = database
            .connection
            .query_row("SELECT count(*) FROM cleanup_jobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(jobs, 0);
    }

    #[test]
    fn trim_rejects_a_lease_for_another_session() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = session_with_outputs();
        database.save(&session, None).unwrap();
        let other = TestSession::new(MODEL, CWD);
        let lease = SessionLease::acquire(&state_dir, other.id).unwrap();

        assert!(matches!(
            database.trim(&lease),
            Err(SessionError::Storage(StorageError::NotFound(_)))
        ));
        assert_eq!(
            database
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap()
                .tool_outputs()
                .len(),
            2
        );
    }

    #[test]
    fn trimmed_session_written_again_becomes_a_candidate_and_drops_stale_jobs() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session = session_with_outputs();
        database.save(&session, None).unwrap();
        let lease = SessionLease::acquire(&state_dir, session.id).unwrap();
        database.trim(&lease).unwrap();
        drop(lease);
        let mut reopened = database
            .load::<TestMessage, Value, Value>(session.id)
            .unwrap();
        reopened.push_message(TestMessage("later".into()));
        reopened.updated_at += 1;
        database.save(&reopened, None).unwrap();
        session.updated_at = reopened.updated_at;
        let transaction = database
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        enqueue_cleanup_jobs(&transaction, session.id, &ARTIFACT_CLEANUP_KINDS).unwrap();
        transaction.commit().unwrap();
        let paths = seed_artifacts(&state_dir, session.id);

        let completed = database.process_cleanup_jobs().unwrap();

        assert_eq!(completed, 0);
        assert!(paths.iter().all(|path| path.exists()));
        assert!(!database.session_facts(None).unwrap()[0].is_trimmed());
        let jobs: i64 = database
            .connection
            .query_row("SELECT count(*) FROM cleanup_jobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(jobs, 0);
    }

    #[test]
    fn trimmed_session_cleanup_waits_while_the_session_is_open() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = session_with_outputs();
        database.save(&session, None).unwrap();
        database.change_stores = Some(held_stores(&[session.id.legacy_base58()]));
        let lease = SessionLease::acquire(&state_dir, session.id).unwrap();
        let transaction = database
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        transaction
            .execute(
                "UPDATE sessions SET trimmed_at = updated_at WHERE id = ?1",
                params![session.id.as_bytes().as_slice()],
            )
            .unwrap();
        enqueue_cleanup_jobs(&transaction, session.id, &ARTIFACT_CLEANUP_KINDS).unwrap();
        transaction.commit().unwrap();
        let paths = seed_artifacts(&state_dir, session.id);

        let completed = database.process_cleanup_jobs().unwrap();
        assert_eq!(completed, 0);
        assert!(paths.iter().all(|path| path.exists()));
        let deferred: i64 = database
            .connection
            .query_row(
                "SELECT count(*) FROM cleanup_jobs WHERE last_error = ?1",
                params![SESSION_OPEN_ELSEWHERE],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(deferred, ARTIFACT_CLEANUP_KINDS.len() as i64);
        drop(lease);
        database
            .connection
            .execute("UPDATE cleanup_jobs SET next_attempt_ms = 0", [])
            .unwrap();

        let completed = database.process_cleanup_jobs().unwrap();

        assert_eq!(completed, ARTIFACT_CLEANUP_KINDS.len() as u64);
        assert!(
            paths.iter().all(|path| !path.exists()),
            "{ARTIFACTS_REMOVED}"
        );
    }

    #[test]
    fn pin_marks_facts_and_rejects_unknown_sessions() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = session_with_outputs();
        database.save(&session, None).unwrap();

        database.set_pinned(session.id, true).unwrap();
        assert!(database.session_facts(None).unwrap()[0].pinned);
        assert_eq!(database.stats().unwrap().pinned_count, 1);
        database.set_pinned(session.id, false).unwrap();
        assert!(!database.session_facts(None).unwrap()[0].pinned);
        assert!(matches!(
            database.set_pinned(SessionId::generate(), true),
            Err(SessionError::Storage(StorageError::NotFound(_)))
        ));
    }

    #[test_case("UPDATE sessions SET title = 'renamed'", true; "a_rename_moves_it")]
    #[test_case("UPDATE sessions SET pin_order = 0", true; "a_pin_moves_it")]
    #[test_case("UPDATE sessions SET archived_at = 1", true; "an_archive_moves_it")]
    #[test_case("UPDATE sessions SET updated_at = updated_at + 1", false; "a_save_that_keeps_the_order_leaves_it")]
    #[test_case("UPDATE sessions SET token_usage = '{\"total\":1}'", false; "usage_leaves_it")]
    #[test_case("INSERT INTO state (scope, key, value, updated_at) VALUES ('s', 'k', '1', 0)", false; "a_state_write_leaves_it")]
    fn the_listing_fingerprint_moves_only_with_what_a_list_shows(write: &str, moves: bool) {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        database.save(&TestSession::new(MODEL, CWD), None).unwrap();
        let before = database.listing_fingerprint().unwrap();

        database.connection.execute(write, []).unwrap();

        assert_eq!(database.listing_fingerprint().unwrap() != before, moves);
    }

    #[test]
    fn session_facts_filter_by_directory_and_report_pending_revert() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut reverting = TestSession::new(MODEL, CWD);
        reverting.meta.pending_revert = Some(super::super::PendingConversationRevert {
            original_head: None,
            target_head: None,
            file_status: None,
        });
        database.save(&reverting, None).unwrap();
        database
            .save(&TestSession::new(MODEL, "/elsewhere"), None)
            .unwrap();

        let all = database.session_facts(None).unwrap();
        let here = database.session_facts(Some(CWD)).unwrap();

        assert_eq!(all.len(), 2);
        assert_eq!(here.len(), 1);
        assert_eq!(here[0].id, reverting.id);
        assert!(here[0].pending_revert);
    }

    #[test]
    fn bundled_sqlite_distrusts_every_database_it_opens() {
        let connection = Connection::open_in_memory().unwrap();

        assert!(
            connection
                .db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE)
                .unwrap()
        );
        assert!(
            !connection
                .db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA)
                .unwrap()
        );
        assert!(
            connection
                .query_row(DOUBLE_QUOTED_STRING, [], |_| Ok(()))
                .is_err()
        );
        assert!(connection.execute_batch(FTS3_TABLE).is_err());
    }

    fn table_rows(connection: &Connection, table: &str) -> Vec<Vec<SqlValue>> {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2"))
            .unwrap();
        let columns = statement.column_count();
        statement
            .query_map([], |row| (0..columns).map(|index| row.get(index)).collect())
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// One row in each table that names a provider account, in a fresh
    /// database.
    fn seed_provider_account_rows(state: &StateDir) -> SessionDatabase {
        let mut database = SessionDatabase::open_state(state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let session_id = session.id.as_bytes().to_vec();
        database
            .connection
            .execute_batch(
                "INSERT INTO provider_account_health VALUES ('anthropic', 'work', '[]', 7, 'spent', 1);
                 INSERT INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, purpose,
                     ephemeral, subscription, input_tokens, output_tokens, cache_creation,
                     cache_read, cost, priced_turns, unpriced_turns, project, worktree)
                     VALUES (0, 'anthropic', 'work', 'model', '/project', 'chat', 0, 1, 1, 2, 3,
                     4, 0.5, 1, 0, '/project', '/project');
                 INSERT INTO cache_warm_episodes (session_id, agent, kind, mode, provider,
                     provider_account, model, cwd, started_at, ended_at, prompt_tokens, warms,
                     input_tokens, cache_read, cache_creation, warm_cost, subscription, outcome,
                     saved_tokens, saved_cost, stop_reason, project, worktree)
                     VALUES ('s', 'main', 'real', 'auto', 'anthropic', 'work', 'model',
                     '/project', 1, 2, 3, 1, 4, 5, 6, 0.1, 1, 'hit', 7, 0.2, 'idle', '/project',
                     '/project');",
            )
            .unwrap();
        database
            .connection
            .execute(
                "INSERT INTO provider_account_switches VALUES (?1, 1, 2, 3, 'anthropic', \
                 'personal', 'work', 'spent')",
                params![session_id],
            )
            .unwrap();
        database
    }

    #[test]
    fn provider_account_tables_migrate_from_the_previous_schema_keeping_their_rows() {
        let (_temp, state) = state_dir();
        let database = seed_provider_account_rows(&state);
        let before = PROVIDER_ACCOUNT_TABLES.map(|table| table_rows(&database.connection, table));
        database
            .connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!(),
                agent_holder_downgrade!(),
                endpoint_usage_downgrade!(),
                reasoning_estimated_downgrade!(),
                provider_account_tables_downgrade!()
            ))
            .unwrap();
        assert_eq!(
            CREDENTIAL_TABLES.map(|table| table_rows(&database.connection, table)),
            before,
            "{PROVIDER_ACCOUNT_ROWS_KEPT}"
        );
        database
            .connection
            .pragma_update(
                None,
                "user_version",
                PROVIDER_ACCOUNT_TABLES_PREVIOUS_SCHEMA,
            )
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        assert_eq!(
            PROVIDER_ACCOUNT_TABLES.map(|table| table_rows(&migrated.connection, table)),
            before,
            "{PROVIDER_ACCOUNT_ROWS_KEPT}"
        );
    }

    #[test]
    fn credential_tables_migrate_from_sixty_six_keeping_their_rows() {
        let (_temp, state) = state_dir();
        let database = seed_provider_account_rows(&state);
        let before = PROVIDER_ACCOUNT_TABLES.map(|table| table_rows(&database.connection, table));
        database
            .connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!(),
                app_activity_downgrade!(),
                hooks_downgrade!(),
                apps_downgrade!(),
                usage_place_downgrade!(),
                remote_content_downgrade!(),
                credential_tables_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", CREDENTIAL_TABLES_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        assert_eq!(
            PROVIDER_ACCOUNT_TABLES.map(|table| table_rows(&migrated.connection, table)),
            before,
            "{CREDENTIAL_ROWS_KEPT}"
        );
    }

    #[test]
    fn usage_places_migrate_from_sixty_eight_placing_every_ledger_row() {
        let (_repos, base) = crate::checkout::fixture::canonical_tempdir();
        let (main, worktree) = crate::checkout::fixture::linked_pair(&base);
        let nested = worktree.join(USAGE_PLACE_NESTED);
        fs::create_dir_all(&nested).unwrap();
        let (_temp, state) = state_dir();
        let database = SessionDatabase::open_state(&state).unwrap();
        for cwd in [nested.to_string_lossy().as_ref(), CWD] {
            database
                .connection
                .execute_batch(&format!(
                    "INSERT INTO usage_ledger (bucket_start, provider, model, cwd, purpose,
                         ephemeral, subscription, input_tokens, output_tokens, cache_creation,
                         cache_read, cost, priced_turns, unpriced_turns)
                         VALUES (0, 'anthropic', 'model', '{cwd}', 'chat', 0, 0, 1, 2, 3, 4, 0.5,
                         1, 0);
                     INSERT INTO tool_ledger (bucket_start, tool, source, cwd, outcome, calls,
                         duration_ms, tokens, latency)
                         VALUES (0, 'shell', 'native', '{cwd}', 'ok', 1, 1, 1, x'');
                     INSERT INTO cache_warm_episodes (session_id, agent, kind, mode, provider,
                         provider_account, model, cwd, started_at, ended_at, prompt_tokens, warms,
                         input_tokens, cache_read, cache_creation, warm_cost, subscription,
                         outcome, saved_tokens, saved_cost, stop_reason)
                         VALUES ('s', 'main', 'real', 'auto', 'anthropic', '', 'model', '{cwd}',
                         1, 2, 3, 1, 4, 5, 6, 0.1, 1, 'saved', 7, 0.2, 'idle');"
                ))
                .unwrap();
        }
        database
            .connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!(),
                app_activity_downgrade!(),
                hooks_downgrade!(),
                apps_downgrade!(),
                usage_place_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", USAGE_PLACE_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        let (_fresh_temp, fresh_state) = state_dir();
        let fresh = SessionDatabase::open_state(&fresh_state).unwrap();

        assert_eq!(
            schema_objects(&migrated),
            schema_objects(&fresh),
            "{MIGRATED_MATCHES_FRESH}"
        );
        let (main, worktree) = (main.to_string_lossy(), worktree.to_string_lossy());
        for table in USAGE_PLACE_TABLES {
            let placed: Vec<(String, String)> = migrated
                .connection
                .prepare(&format!(
                    "SELECT project, worktree FROM {table} ORDER BY cwd = '{CWD}'"
                ))
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(
                placed,
                [
                    (main.to_string(), worktree.to_string()),
                    (CWD.to_owned(), CWD.to_owned())
                ],
                "{table}: {OLD_ROWS_PLACED}"
            );
        }
    }

    /// A fresh database holding `ledger` and one session's `models` as
    /// schema 85 filed them, opened again so it migrates.
    fn migrate_endpoint_usage(
        state: &StateDir,
        ledger: &[(&str, &str, &str, i64)],
        models: &[(&str, i64, Option<f64>)],
    ) -> SessionDatabase {
        let mut database = SessionDatabase::open_state(state).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        for (provider, model, purpose, input) in ledger {
            database
                .connection
                .execute(
                    "INSERT INTO usage_ledger (bucket_start, provider, model, cwd, purpose, \
                         ephemeral, subscription, input_tokens, output_tokens, cache_creation, \
                         cache_read, cost, priced_turns, unpriced_turns, project, worktree) \
                     VALUES (0, ?1, ?2, ?3, ?4, 0, 0, ?5, 0, 0, 0, 0.0, 1, 0, ?3, ?3)",
                    params![provider, model, CWD, purpose, input],
                )
                .unwrap();
        }
        for (model, input, cost) in models {
            database
                .connection
                .execute(
                    "INSERT INTO model_usage (session_id, model, input_tokens, output_tokens, \
                         cache_creation, cache_read, cost, no_cost_estimate) \
                     VALUES (?1, ?2, ?3, 0, 0, 0, ?4, 1)",
                    params![session.id.as_bytes().as_slice(), model, input, cost],
                )
                .unwrap();
        }
        database
            .connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!(),
                agent_holder_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", ENDPOINT_USAGE_PREVIOUS_SCHEMA)
            .unwrap();
        drop(database);
        SessionDatabase::open_state(state).unwrap()
    }

    fn ledger_spend(connection: &Connection) -> Vec<(String, String, String, i64)> {
        connection
            .prepare(
                "SELECT provider, model, purpose, input_tokens FROM usage_ledger ORDER BY 1, 2, 3",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn model_spend(connection: &Connection) -> Vec<(String, i64, Option<f64>)> {
        connection
            .prepare("SELECT model, input_tokens, cost FROM model_usage ORDER BY 1")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn owned<const N: usize>(
        rows: [(&str, &str, &str, i64); N],
    ) -> Vec<(String, String, String, i64)> {
        rows.map(|(provider, model, purpose, input)| {
            (provider.into(), model.into(), purpose.into(), input)
        })
        .into()
    }

    fn priced<const N: usize>(rows: [(&str, i64); N]) -> Vec<(String, i64, Option<f64>)> {
        rows.map(|(model, input)| (model.into(), input, None))
            .into()
    }

    #[test]
    fn endpoint_usage_migrates_by_purpose_and_downgrades_back() {
        let (_temp, state) = state_dir();
        let legacy = LEGACY_MODEL_USAGE.map(|(model, input)| (model, input, None));

        let migrated = migrate_endpoint_usage(&state, &LEGACY_LEDGER, &legacy);

        assert_eq!(migrated.stats().unwrap().schema_version, SCHEMA_VERSION);
        assert_eq!(
            ledger_spend(&migrated.connection),
            owned(FILED_LEDGER),
            "{ENDPOINT_USAGE_FILED}"
        );
        assert_eq!(
            model_spend(&migrated.connection),
            priced(FILED_MODEL_USAGE),
            "{ENDPOINT_USAGE_FILED}"
        );
        migrated
            .connection
            .execute_batch(endpoint_usage_downgrade!())
            .unwrap();
        let mut legacy_ledger = owned(LEGACY_LEDGER);
        legacy_ledger.sort();
        assert_eq!(
            ledger_spend(&migrated.connection),
            legacy_ledger,
            "{ENDPOINT_USAGE_RESTORED}"
        );
        assert_eq!(
            model_spend(&migrated.connection),
            priced(LEGACY_MODEL_USAGE),
            "{ENDPOINT_USAGE_RESTORED}"
        );
    }

    #[test]
    fn endpoint_usage_migration_adds_up_spend_that_meets() {
        let (_temp, state) = state_dir();
        let filed = "decisions:ninfer";
        let ledger = [
            ("ninfer", "decision-1", "decision", 3),
            (filed, "decision-1", "decision", 10),
        ];
        let models = [
            ("ninfer/decision-1", 3, Some(0.5)),
            ("decisions:ninfer/decision-1", 10, None),
        ];

        let migrated = migrate_endpoint_usage(&state, &ledger, &models);

        assert_eq!(
            ledger_spend(&migrated.connection),
            owned([(filed, "decision-1", "decision", 13)]),
            "{ENDPOINT_USAGE_ADDED_UP}"
        );
        assert_eq!(
            model_spend(&migrated.connection),
            [("decisions:ninfer/decision-1".to_owned(), 13, Some(0.5))],
            "{ENDPOINT_USAGE_ADDED_UP}"
        );
    }

    #[test]
    fn endpoint_usage_downgrade_adds_up_spend_that_meets() {
        let (_temp, state) = state_dir();
        let ledger = [
            ("decisions:ninfer", "decision-1", "decision", 10),
            ("ninfer", "decision-1", "chat", 3),
        ];
        let models = [
            ("ninfer/decision-1", 3, Some(0.5)),
            ("decisions:ninfer/decision-1", 10, None),
        ];
        let migrated = migrate_endpoint_usage(&state, &ledger, &models);
        migrated
            .connection
            .execute(
                "INSERT INTO usage_ledger (bucket_start, provider, model, cwd, purpose, ephemeral, \
                     subscription, input_tokens, output_tokens, cache_creation, cache_read, cost, \
                     priced_turns, unpriced_turns, project, worktree) \
                 VALUES (0, 'ninfer', 'decision-1', ?1, 'decision', 0, 0, 3, 0, 0, 0, 0.0, 1, 0, \
                     ?1, ?1)",
                [CWD],
            )
            .unwrap();

        migrated
            .connection
            .execute_batch(endpoint_usage_downgrade!())
            .unwrap();

        assert_eq!(
            ledger_spend(&migrated.connection),
            owned([
                ("ninfer", "decision-1", "chat", 3),
                ("ninfer", "decision-1", "decision", 13),
            ]),
            "{ENDPOINT_USAGE_ADDED_UP}"
        );
        assert_eq!(
            model_spend(&migrated.connection),
            [("ninfer/decision-1".to_owned(), 13, Some(0.5))],
            "{ENDPOINT_USAGE_ADDED_UP}"
        );
    }

    mod selective {
        use std::collections::BTreeSet;
        use std::sync::atomic::Ordering;

        use rusqlite::params;
        use rusqlite::types::Value as SqlValue;
        use serde::{Deserialize, Serialize};
        use serde_json::{Value, json};
        use tempfile::TempDir;
        use test_case::test_case;

        use super::{
            CEILING_ADMITTED_ABOVE, CWD, MODEL, TestMessage, TestSession, messages, state_dir,
            task_spec,
        };
        use crate::id::SessionId;
        use crate::sessions::database::{
            RewriteTargets, SessionCursor, eager_load_limit, id_from_bytes, set_eager_load_limit,
        };
        use crate::sessions::{
            ProjectedRows, SessionDatabase, SessionError, SessionOpenRetry, SessionRows,
            StreamFacts, ToolOutcome,
        };

        const KEPT_CALL: &str = "kept";
        const KEPT_NESTED_CALL: &str = "kept:child";
        const UNREAD_CALL: &str = "unread-a";
        const OTHER_UNREAD_CALL: &str = "unread-b";
        const NEW_CALL: &str = "new";
        const KEPT_STREAM: &str = "stream-kept";
        const UNREAD_STREAM: &str = "stream-unread";
        const EMPTY_STREAM: &str = "stream-empty";
        const LOADED_UNREAD: [&str; 3] = [UNREAD_CALL, OTHER_UNREAD_CALL, UNREAD_STREAM];
        const SPEC_MODEL: &str = "spec/model";
        const AMENDED_DURATION_MS: u64 = 42;
        const RETIRED_CALL: &str = "retired";
        const SAME_AS_FULL_LOAD: &str =
            "a selectively loaded session must store what a fully loaded one does";
        const UNREAD_ROW_WRITTEN: &str = "a save must never write a row the session holds unread";
        const UNCHANGED_ROW_WRITTEN: &str =
            "a delta save must write only the unread rows the session replaced or removed";
        const LOGGED_TABLES: [(&str, &str); 3] = [
            ("tool_outputs", "tool_id"),
            ("subagent_streams", "subagent_id"),
            ("subagent_history_items", "subagent_id"),
        ];
        const LOGGED_EVENTS: [(&str, &str); 3] =
            [("INSERT", "NEW"), ("UPDATE", "NEW"), ("DELETE", "OLD")];

        #[derive(Debug, PartialEq)]
        struct StoredState {
            root: (i64, i64, i64, i64),
            history: Vec<(i64, Vec<u8>)>,
            outputs: Vec<(String, Vec<u8>, i64, Option<String>)>,
            streams: Vec<(String, Option<String>)>,
            items: Vec<(String, i64, Vec<u8>, i64)>,
        }

        #[derive(Clone, Copy, Debug)]
        enum Change {
            Nothing,
            Append,
            ReplaceUnreadOutput,
            ReplaceUnreadStream,
            RemoveUnreadStream,
            RemoveUnreadOutput,
            AmendUnreadRecord,
            HydrateEverything,
        }

        impl Change {
            /// The rows read in at load that a delta save of this change writes.
            fn replaces(self) -> &'static [&'static str] {
                match self {
                    Self::Nothing | Self::Append | Self::HydrateEverything => &[],
                    Self::ReplaceUnreadOutput | Self::AmendUnreadRecord => &[UNREAD_CALL],
                    Self::ReplaceUnreadStream | Self::RemoveUnreadStream => &[UNREAD_STREAM],
                    Self::RemoveUnreadOutput => &[UNREAD_CALL, UNREAD_STREAM],
                }
            }
        }

        /// How a save finds what to write: by its cursor, without one, or with
        /// one whose rewrite clock it cannot read, which falls back to a full save.
        #[derive(Clone, Copy, Debug)]
        enum Save {
            Delta,
            NoCursor,
            Fallback,
        }

        impl Save {
            fn run(
                self,
                database: &mut SessionDatabase,
                session: &TestSession,
                cursor: &SessionCursor,
            ) -> Result<SessionCursor, SessionError> {
                match self {
                    Self::Delta => database.save(session, Some(cursor)),
                    Self::NoCursor => database.save(session, None),
                    Self::Fallback => {
                        let mut unreadable = cursor.clone();
                        unreadable.saved_rewrites = u64::MAX;
                        assert!(RewriteTargets::since(session, &unreadable).is_none());
                        database.save(session, Some(&unreadable))
                    }
                }
            }
        }

        fn stored_state(database: &SessionDatabase, id: SessionId) -> StoredState {
            let connection = &database.connection;
            let id = id.as_bytes().to_vec();
            let rows = |sql: &str| {
                let mut statement = connection.prepare(sql).unwrap();
                statement
                    .query_map(params![id], |row| {
                        (0..row.as_ref().column_count())
                            .map(|column| row.get::<_, SqlValue>(column))
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap()
            };
            let text = |value: &SqlValue| match value {
                SqlValue::Text(text) => Some(text.clone()),
                _ => None,
            };
            let blob = |value: &SqlValue| match value {
                SqlValue::Blob(blob) => blob.clone(),
                other => panic!("expected a blob, found {other:?}"),
            };
            let int = |value: &SqlValue| match value {
                SqlValue::Integer(value) => *value,
                other => panic!("expected an integer, found {other:?}"),
            };
            let root = rows(
                "SELECT logical_bytes, history_item_count, tool_output_count, subagent_item_count \
                 FROM sessions WHERE id = ?1",
            );
            StoredState {
                root: (
                    int(&root[0][0]),
                    int(&root[0][1]),
                    int(&root[0][2]),
                    int(&root[0][3]),
                ),
                history: rows(
                    "SELECT ordinal, payload FROM main_history_items WHERE session_id = ?1 \
                     ORDER BY ordinal",
                )
                .iter()
                .map(|row| (int(&row[0]), blob(&row[1])))
                .collect(),
                outputs: rows(
                    "SELECT tool_id, payload, byte_count, record FROM tool_outputs \
                     WHERE session_id = ?1 ORDER BY tool_id",
                )
                .iter()
                .map(|row| {
                    (
                        text(&row[0]).unwrap(),
                        blob(&row[1]),
                        int(&row[2]),
                        text(&row[3]),
                    )
                })
                .collect(),
                streams: rows(
                    "SELECT subagent_id, task_spec FROM subagent_streams WHERE session_id = ?1 \
                     ORDER BY subagent_id",
                )
                .iter()
                .map(|row| (text(&row[0]).unwrap(), text(&row[1])))
                .collect(),
                items: rows(
                    "SELECT subagent_id, ordinal, payload, byte_count FROM subagent_history_items \
                     WHERE session_id = ?1 ORDER BY subagent_id, ordinal",
                )
                .iter()
                .map(|row| {
                    (
                        text(&row[0]).unwrap(),
                        int(&row[1]),
                        blob(&row[2]),
                        int(&row[3]),
                    )
                })
                .collect(),
            }
        }

        /// Logs from here on the key of every tool output, stream and stream
        /// item `database` inserts, updates or deletes, which [`written`] reads.
        fn log_writes(database: &SessionDatabase) {
            let mut sql = String::from("CREATE TEMP TABLE writes (key TEXT NOT NULL);");
            for (table, column) in LOGGED_TABLES {
                for (event, row) in LOGGED_EVENTS {
                    sql.push_str(&format!(
                        "CREATE TEMP TRIGGER log_{table}_{event} AFTER {event} ON main.{table} \
                         BEGIN INSERT INTO writes VALUES ({row}.{column}); END;"
                    ));
                }
            }
            database.connection.execute_batch(&sql).unwrap();
        }

        fn written(database: &SessionDatabase) -> BTreeSet<String> {
            let mut statement = database
                .connection
                .prepare("SELECT DISTINCT key FROM writes")
                .unwrap();
            statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        }

        fn unread_keys(session: &TestSession) -> BTreeSet<String> {
            LOADED_UNREAD
                .into_iter()
                .filter(|key| session.is_deferred_output(key) || session.is_deferred_stream(key))
                .map(str::to_owned)
                .collect()
        }

        fn stored_session() -> TestSession {
            let mut session = TestSession::new(MODEL, CWD);
            for call in [
                KEPT_CALL,
                UNREAD_CALL,
                OTHER_UNREAD_CALL,
                KEPT_STREAM,
                UNREAD_STREAM,
                EMPTY_STREAM,
            ] {
                session.push_message(TestMessage(call.into()));
            }
            for call in [KEPT_CALL, KEPT_NESTED_CALL, UNREAD_CALL, OTHER_UNREAD_CALL] {
                session.insert_tool_output(call.into(), json!({ "call": call }));
            }
            session.amend_tool_record(UNREAD_CALL, |record| record.outcome = Some(ToolOutcome::Ok));
            session.set_subagent_messages(KEPT_STREAM.into(), messages(&["kept-1"]));
            session.set_subagent_history(
                UNREAD_STREAM.into(),
                messages(&["unread-1", "unread-2"]),
                Some(task_spec(SPEC_MODEL)),
            );
            session.set_subagent_messages(EMPTY_STREAM.into(), Vec::new());
            session
        }

        fn start_rows(_: &TestSession) -> SessionRows {
            SessionRows {
                calls: vec![KEPT_CALL.into()],
                streams: vec![KEPT_STREAM.into()],
            }
        }

        fn open_selective(
            database: &SessionDatabase,
            id: SessionId,
        ) -> (TestSession, SessionCursor) {
            let retry = SessionOpenRetry::new(id, &|_| unreachable!(), &|| false);
            database
                .load_selective_for_session(id, &retry, start_rows)
                .unwrap()
        }

        fn saved(session: &TestSession) -> (TempDir, SessionDatabase) {
            let (temp, state_dir) = state_dir();
            let mut database = SessionDatabase::open(&state_dir).unwrap();
            session.base_write_version.store(-1, Ordering::Release);
            database.save(session, None).unwrap();
            (temp, database)
        }

        fn change(database: &SessionDatabase, session: &mut TestSession, change: Change) {
            match change {
                Change::Nothing => {}
                Change::Append => {
                    session.push_message(TestMessage(NEW_CALL.into()));
                    session.insert_tool_output(NEW_CALL.into(), json!({ "call": NEW_CALL }));
                    session
                        .set_subagent_messages(KEPT_STREAM.into(), messages(&["kept-1", "kept-2"]));
                }
                Change::ReplaceUnreadOutput => {
                    session.insert_tool_output(UNREAD_CALL.into(), json!({ "replaced": true }));
                }
                Change::ReplaceUnreadStream => session.set_subagent_history(
                    UNREAD_STREAM.into(),
                    messages(&["unread-1", "unread-2", "unread-3"]),
                    Some(task_spec(SPEC_MODEL)),
                ),
                Change::RemoveUnreadStream => session.prune_orphans(|message| {
                    (message.0 != UNREAD_STREAM)
                        .then(|| message.0.clone())
                        .into_iter()
                        .collect()
                }),
                Change::RemoveUnreadOutput => session.prune_orphans(|message| {
                    (![UNREAD_STREAM, UNREAD_CALL].contains(&message.0.as_str()))
                        .then(|| message.0.clone())
                        .into_iter()
                        .collect()
                }),
                Change::AmendUnreadRecord => {
                    database
                        .hydrate(
                            session,
                            &SessionRows {
                                calls: vec![UNREAD_CALL.into()],
                                streams: Vec::new(),
                            },
                        )
                        .unwrap();
                    session.amend_tool_record(UNREAD_CALL, |record| {
                        record.duration_ms = Some(AMENDED_DURATION_MS);
                    });
                }
                Change::HydrateEverything => database.hydrate_all(session).unwrap(),
            }
        }

        #[test]
        fn selective_load_reads_only_the_rows_asked_for() {
            let (_temp, database) = saved(&stored_session());
            let id = stored_session_id(&database);

            let (session, _) = open_selective(&database, id);

            let mut resident: Vec<&str> =
                session.tool_outputs().keys().map(String::as_str).collect();
            resident.sort_unstable();
            assert_eq!(resident, [KEPT_CALL, KEPT_NESTED_CALL]);
            assert_eq!(session.deferred_tool_output_count(), 2);
            assert!(session.is_deferred_stream(UNREAD_STREAM));
            assert_eq!(session.deferred_stream_count(), 1);
            assert_eq!(session.subagent_messages()[KEPT_STREAM].len(), 1);
            assert!(session.subagent_messages()[EMPTY_STREAM].is_empty());
            assert_eq!(
                session.subagent_task_specs.get(UNREAD_STREAM),
                Some(&task_spec(SPEC_MODEL))
            );
        }

        #[test_case(Change::Nothing ; "unchanged")]
        #[test_case(Change::HydrateEverything ; "after_hydrating_everything")]
        fn a_delta_save_of_rows_only_read_writes_nothing(changed: Change) {
            let (_temp, mut database) = saved(&stored_session());
            let id = stored_session_id(&database);
            let before = stored_state(&database, id);
            let (mut session, cursor) = open_selective(&database, id);
            change(&database, &mut session, changed);
            assert_eq!(session.rewrites, 0);
            log_writes(&database);

            database.save(&session, Some(&cursor)).unwrap();

            assert_eq!(
                written(&database),
                BTreeSet::new(),
                "{UNCHANGED_ROW_WRITTEN}"
            );
            assert_eq!(stored_state(&database, id), before);
        }

        #[test]
        fn amending_an_unread_record_after_hydrating_it_reaches_storage() {
            let (_temp, mut database) = saved(&stored_session());
            let id = stored_session_id(&database);
            let (mut session, cursor) = open_selective(&database, id);

            change(&database, &mut session, Change::AmendUnreadRecord);
            database.save(&session, Some(&cursor)).unwrap();

            let record = database.tool_record(id, UNREAD_CALL).unwrap().unwrap();
            assert_eq!(record.duration_ms, Some(AMENDED_DURATION_MS));
            assert_eq!(record.outcome, Some(ToolOutcome::Ok));
        }

        #[test]
        fn a_new_record_refuses_a_session_with_unread_rows() {
            let (_temp, database) = saved(&stored_session());
            let (session, _) = open_selective(&database, stored_session_id(&database));
            let (_other_temp, other_state_dir) = state_dir();
            let mut other = SessionDatabase::open(&other_state_dir).unwrap();
            session.base_write_version.store(-1, Ordering::Release);

            assert!(matches!(
                other.save(&session, None),
                Err(SessionError::DeferredRows { id }) if id == session.id
            ));
        }

        #[test_case(Change::Nothing, Save::Delta ; "nothing_delta")]
        #[test_case(Change::Nothing, Save::NoCursor ; "nothing_no_cursor")]
        #[test_case(Change::Nothing, Save::Fallback ; "nothing_fallback")]
        #[test_case(Change::Append, Save::Delta ; "append_delta")]
        #[test_case(Change::Append, Save::NoCursor ; "append_no_cursor")]
        #[test_case(Change::Append, Save::Fallback ; "append_fallback")]
        #[test_case(Change::ReplaceUnreadOutput, Save::Delta ; "replace_unread_output_delta")]
        #[test_case(Change::ReplaceUnreadOutput, Save::NoCursor ; "replace_unread_output_no_cursor")]
        #[test_case(Change::ReplaceUnreadOutput, Save::Fallback ; "replace_unread_output_fallback")]
        #[test_case(Change::ReplaceUnreadStream, Save::Delta ; "replace_unread_stream_delta")]
        #[test_case(Change::ReplaceUnreadStream, Save::NoCursor ; "replace_unread_stream_no_cursor")]
        #[test_case(Change::ReplaceUnreadStream, Save::Fallback ; "replace_unread_stream_fallback")]
        #[test_case(Change::RemoveUnreadStream, Save::Delta ; "remove_unread_stream_delta")]
        #[test_case(Change::RemoveUnreadStream, Save::NoCursor ; "remove_unread_stream_no_cursor")]
        #[test_case(Change::RemoveUnreadStream, Save::Fallback ; "remove_unread_stream_fallback")]
        #[test_case(Change::RemoveUnreadOutput, Save::Delta ; "remove_unread_output_delta")]
        #[test_case(Change::RemoveUnreadOutput, Save::NoCursor ; "remove_unread_output_no_cursor")]
        #[test_case(Change::RemoveUnreadOutput, Save::Fallback ; "remove_unread_output_fallback")]
        #[test_case(Change::AmendUnreadRecord, Save::Delta ; "amend_unread_record_delta")]
        #[test_case(Change::AmendUnreadRecord, Save::NoCursor ; "amend_unread_record_no_cursor")]
        #[test_case(Change::AmendUnreadRecord, Save::Fallback ; "amend_unread_record_fallback")]
        #[test_case(Change::HydrateEverything, Save::Delta ; "hydrate_everything_delta")]
        #[test_case(Change::HydrateEverything, Save::NoCursor ; "hydrate_everything_no_cursor")]
        #[test_case(Change::HydrateEverything, Save::Fallback ; "hydrate_everything_fallback")]
        fn a_selectively_loaded_session_saves_what_a_full_load_does(changed: Change, save: Save) {
            let session = stored_session();
            let (_selective_temp, mut selective) = saved(&session);
            let (_full_temp, mut loaded) = saved(&session);

            let (mut partial, partial_cursor) = open_selective(&selective, session.id);
            change(&selective, &mut partial, changed);
            log_writes(&selective);
            save.run(&mut selective, &partial, &partial_cursor).unwrap();
            let (mut whole, whole_cursor) = loaded
                .load_with_cursor::<TestMessage, Value, Value>(session.id)
                .unwrap();
            change(&loaded, &mut whole, changed);
            save.run(&mut loaded, &whole, &whole_cursor).unwrap();

            assert_eq!(
                stored_state(&selective, session.id),
                stored_state(&loaded, session.id),
                "{SAME_AS_FULL_LOAD}"
            );
            let written = written(&selective);
            assert!(
                written.is_disjoint(&unread_keys(&partial)),
                "{UNREAD_ROW_WRITTEN}: {written:?}"
            );
            if matches!(save, Save::Delta) {
                let replaced: BTreeSet<String> = written
                    .into_iter()
                    .filter(|key| LOADED_UNREAD.contains(&key.as_str()))
                    .collect();
                let expected: BTreeSet<String> = changed
                    .replaces()
                    .iter()
                    .map(|key| key.to_string())
                    .collect();
                assert_eq!(replaced, expected, "{UNCHANGED_ROW_WRITTEN}");
            }
            let reloaded = selective
                .load::<TestMessage, Value, Value>(session.id)
                .unwrap();
            assert_eq!(reloaded.subagent_messages(), whole.subagent_messages());
        }

        #[test_case(Change::ReplaceUnreadStream, Save::Delta ; "replaced_stream_delta")]
        #[test_case(Change::ReplaceUnreadStream, Save::Fallback ; "replaced_stream_fallback")]
        #[test_case(Change::RemoveUnreadStream, Save::Delta ; "removed_stream_delta")]
        #[test_case(Change::RemoveUnreadStream, Save::Fallback ; "removed_stream_fallback")]
        fn a_save_of_a_copy_over_rows_a_newer_save_replaced_is_refused(
            changed: Change,
            save: Save,
        ) {
            let (_temp, mut database) = saved(&stored_session());
            let id = stored_session_id(&database);
            let (mut newer, cursor) = open_selective(&database, id);
            let older = newer.clone();
            change(&database, &mut newer, changed);
            let cursor = database.save(&newer, Some(&cursor)).unwrap();
            let committed = stored_state(&database, id);
            let mut stale = older.clone();
            stale.insert_tool_output(KEPT_CALL.into(), json!({ "rewritten": true }));
            if matches!(save, Save::Delta) {
                assert!(RewriteTargets::since(&stale, &cursor).is_some());
            }

            let refused = save.run(&mut database, &stale, &cursor);

            assert!(
                matches!(refused, Err(SessionError::StaleUnreadRows { id: refused }) if refused == id),
                "{refused:?}"
            );
            assert_eq!(stored_state(&database, id), committed);
            database.load::<TestMessage, Value, Value>(id).unwrap();
        }

        #[test]
        fn reading_rows_a_newer_save_removed_is_refused() {
            let (_temp, mut database) = saved(&stored_session());
            let id = stored_session_id(&database);
            let (mut newer, cursor) = open_selective(&database, id);
            let mut stale = newer.clone();
            change(&database, &mut newer, Change::RemoveUnreadStream);
            database.save(&newer, Some(&cursor)).unwrap();

            let streams = SessionRows {
                calls: Vec::new(),
                streams: vec![UNREAD_STREAM.into()],
            };
            assert!(stale.unread_rows() != newer.unread_rows());
            assert!(matches!(
                database.hydrate(&mut stale.clone(), &streams),
                Err(SessionError::StaleUnreadRows { .. })
            ));
            assert!(matches!(
                database.hydrate_all(&mut stale),
                Err(SessionError::StaleUnreadRows { .. })
            ));
        }

        #[test]
        fn a_session_past_the_ceiling_opens_selectively_and_keeps_its_unread_rows() {
            let (_temp, mut database) = saved(&stored_session());
            let id = stored_session_id(&database);
            let unread_rows = |database: &SessionDatabase| {
                let mut stored = stored_state(database, id);
                stored
                    .outputs
                    .retain(|row| LOADED_UNREAD.contains(&row.0.as_str()));
                stored
                    .items
                    .retain(|row| LOADED_UNREAD.contains(&row.0.as_str()));
                (stored.outputs, stored.items)
            };
            let before = unread_rows(&database);
            let retry = SessionOpenRetry::new(id, &|_| unreachable!(), &|| false);
            let ceiling = eager_load_limit();
            set_eager_load_limit(1);

            let (mut session, cursor) = open_selective(&database, id);
            let shown = database
                .load_projecting_shown_for_session::<TestMessage, Value, Value, StreamFacts>(
                    id,
                    &retry,
                    |session, _| ProjectedRows {
                        rows: start_rows(session),
                        projected: Vec::new(),
                    },
                    |_| vec![UNREAD_CALL.into()],
                );
            let full = database.load::<TestMessage, Value, Value>(id);
            set_eager_load_limit(ceiling);

            let (_, shown) = shown.unwrap();
            assert!(shown.outputs.contains_key(UNREAD_CALL));
            assert!(
                matches!(full, Err(SessionError::LoadBudgetExceeded { .. })),
                "{CEILING_ADMITTED_ABOVE}"
            );
            change(&database, &mut session, Change::Append);
            database.save(&session, Some(&cursor)).unwrap();
            assert_eq!(unread_rows(&database), before);
        }

        #[test]
        fn a_copy_reads_as_its_session_until_either_changes_what_it_holds_unread() {
            let (_temp, database) = saved(&stored_session());
            let (mut session, _) = open_selective(&database, stored_session_id(&database));
            let copy = session.clone();
            assert!(copy.unread_rows() == session.unread_rows());

            session.insert_tool_output(KEPT_CALL.into(), json!({ "rewritten": true }));
            assert!(copy.unread_rows() == session.unread_rows());

            database
                .hydrate(
                    &mut session,
                    &SessionRows {
                        calls: vec![OTHER_UNREAD_CALL.into()],
                        streams: Vec::new(),
                    },
                )
                .unwrap();
            assert!(copy.unread_rows() != session.unread_rows());
        }

        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        enum KnownOutput {
            Known(u64),
        }

        type KnownSession = crate::sessions::Session<TestMessage, Value, KnownOutput>;

        /// A record holding `KEPT_CALL`'s output and `RETIRED_CALL`'s, which
        /// this build cannot read, with an outcome on its record.
        fn retired_record() -> (TempDir, SessionDatabase, SessionId) {
            let mut session = TestSession::new(MODEL, CWD);
            session.insert_tool_output(KEPT_CALL.into(), json!({ "Known": 1 }));
            session.insert_tool_output(RETIRED_CALL.into(), json!({ "Retired": {} }));
            session.amend_tool_record(RETIRED_CALL, |record| {
                record.outcome = Some(ToolOutcome::Ok);
            });
            let (temp, database) = saved(&session);
            (temp, database, session.id)
        }

        fn open_unread(database: &SessionDatabase, id: SessionId) -> (KnownSession, SessionCursor) {
            let retry = SessionOpenRetry::new(id, &|_| unreachable!(), &|| false);
            let (mut session, cursor) = database
                .load_selective_for_session(id, &retry, |_| SessionRows::default())
                .unwrap();
            database
                .hydrate(
                    &mut session,
                    &SessionRows {
                        calls: vec![RETIRED_CALL.into()],
                        streams: Vec::new(),
                    },
                )
                .unwrap();
            (session, cursor)
        }

        #[test]
        fn an_unreadable_output_read_in_is_dropped_as_a_full_load_drops_it() {
            let (_temp, mut database, id) = retired_record();
            let (loaded, cursor) = open_unread(&database, id);

            assert_eq!(loaded.unreadable_tool_outputs(), [RETIRED_CALL]);
            assert_eq!(
                loaded.tool_records()[RETIRED_CALL].outcome,
                Some(ToolOutcome::Ok)
            );
            database.save(&loaded, Some(&cursor)).unwrap();

            let stored = stored_state(&database, id);
            let ids: Vec<&str> = stored.outputs.iter().map(|row| row.0.as_str()).collect();
            assert_eq!(ids, [KEPT_CALL]);
            assert_eq!(stored.root.2, 1);
        }

        #[test]
        fn an_unreadable_output_replaced_after_amending_its_record_is_stored_whole() {
            let (_selective_temp, mut selective, id) = retired_record();
            let (_full_temp, mut loaded, _) = retired_record();
            let replace = |session: &mut KnownSession| {
                session.amend_tool_record(RETIRED_CALL, |record| {
                    record.duration_ms = Some(AMENDED_DURATION_MS);
                });
                session.insert_tool_output(RETIRED_CALL.into(), KnownOutput::Known(2));
            };
            let (mut partial, partial_cursor) = open_unread(&selective, id);
            replace(&mut partial);
            selective.save(&partial, Some(&partial_cursor)).unwrap();
            let full_id = stored_session_id(&loaded);
            let (mut whole, whole_cursor) = loaded
                .load_with_cursor::<TestMessage, Value, KnownOutput>(full_id)
                .unwrap();
            replace(&mut whole);
            loaded.save(&whole, Some(&whole_cursor)).unwrap();

            for (database, id) in [(&selective, id), (&loaded, full_id)] {
                let reloaded = database
                    .load::<TestMessage, Value, KnownOutput>(id)
                    .unwrap();
                assert_eq!(
                    reloaded.tool_outputs()[RETIRED_CALL].as_ref(),
                    &KnownOutput::Known(2)
                );
                let record = &reloaded.tool_records()[RETIRED_CALL];
                assert_eq!(record.outcome, Some(ToolOutcome::Ok));
                assert_eq!(record.duration_ms, Some(AMENDED_DURATION_MS));
            }
        }

        fn stored_session_id(database: &SessionDatabase) -> SessionId {
            let id: Vec<u8> = database
                .connection
                .query_row("SELECT id FROM sessions", [], |row| row.get(0))
                .unwrap();
            id_from_bytes(&id, "sessions.id").unwrap()
        }
    }
}
