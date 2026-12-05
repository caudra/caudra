//! Schema 66: direct remote Workcell connections and managed sandboxes are
//! gone, so every session bound to either goes, as a delete would take it,
//! with the permission rules, trust, and state that only they could use. The
//! columns that told their workspaces apart go last.
//!
//! A delete leaves what other sessions share keyed by the session's id: mail
//! and its cursors, work claims, whose leases lapse, agent bindings, memory
//! reads, and permission receipts. So does this step. Only the open tabs are
//! pruned, since the live terminal UI that drops a deleted tab is not running.

use std::collections::HashSet;

use rusqlite::{Transaction, params};
use serde_json::Value;

use super::{
    DELETION_CLEANUP_KINDS, LOCAL_SESSIONS_SCHEMA, OptionalExtension, PERMISSION_METADATA_KEY,
    PERMISSION_RULES_KEY, STATE_SCOPE_GLOBAL, SessionError, bump_linked_board_clocks,
    enqueue_cleanup_jobs, id_from_bytes,
};
use crate::id::SessionId;
use crate::state::remove_deleted_workspace_tabs;
use crate::workspace_binding::LOCAL_SOURCE;

const REMOTE_SUBJECTS: [&str; 2] = ["remote_workcell", "remote_native"];
const REMOTE_EXECUTOR: &str = "remote_workcell";
const REMOTE_RESOURCE_KINDS: [&str; 3] = ["remote_file", "remote_directory", "remote_resource"];
const REMOTE_SELECTORS: [&str; 2] = ["remote_resource", "remote_subtree"];
/// Sessions whose rules one read holds, so the rules of many large sessions
/// never sit in memory together.
const RULES_PAGE: i64 = 64;
/// A plan only a remote workspace could hold, which no build reads any more.
const RETIRED_PLAN_TARGET: &str = "
UPDATE sessions SET
    logical_bytes = logical_bytes - length(CAST(metadata AS BLOB))
        + length(CAST(json_remove(metadata, '$.plan_target', '$.plan_path') AS BLOB)),
    metadata = json_remove(metadata, '$.plan_target', '$.plan_path')
    WHERE json_extract(metadata, '$.plan_target.kind') = 'plan_ref';
";
/// Remote asset trust, the last sandbox a directory used, and a workbench
/// left on the Transfer view, which now opens on the explorer.
const RETIRED_STATE: &str = "
DELETE FROM state WHERE scope LIKE 'remote-asset:%';
DELETE FROM state WHERE key = 'sandbox.last_source';
UPDATE state SET value = json_set(value, '$.sidebar', 'explorer')
    WHERE key = 'ui.workbench' AND json_extract(value, '$.sidebar') = 'transfer';
";

pub(super) fn retire_remote_workspaces(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    let deleted = delete_remote_sessions(transaction)?;
    remove_deleted_workspace_tabs(transaction, &deleted)?;
    filter_global_rules(transaction)?;
    filter_session_rules(transaction)?;
    transaction.execute_batch(RETIRED_PLAN_TARGET)?;
    transaction.execute_batch(RETIRED_STATE)?;
    transaction.execute_batch(LOCAL_SESSIONS_SCHEMA)?;
    Ok(())
}

fn delete_remote_sessions(
    transaction: &Transaction<'_>,
) -> Result<HashSet<SessionId>, SessionError> {
    let remote = {
        let mut select = transaction.prepare(
            "SELECT id, write_version FROM sessions WHERE workspace_source NOT IN ('', ?1)",
        )?;
        select
            .query_map([LOCAL_SOURCE], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut deleted = HashSet::with_capacity(remote.len());
    for (id, write_version) in &remote {
        let id = id_from_bytes(id, "sessions.id")?;
        deleted.insert(id);
        bump_linked_board_clocks(transaction, id)?;
        transaction.execute(
            "DELETE FROM sessions WHERE id = ?1",
            [id.as_bytes().as_slice()],
        )?;
        transaction.execute(
            "INSERT INTO session_tombstones (session_id, deleted_version) VALUES (?1, ?2) \
             ON CONFLICT(session_id) DO UPDATE SET deleted_version = excluded.deleted_version",
            params![id.as_bytes().as_slice(), write_version],
        )?;
        enqueue_cleanup_jobs(transaction, id, &DELETION_CLEANUP_KINDS)?;
    }
    tracing::info!(
        deleted = remote.len(),
        "deleted sessions bound to a remote workspace"
    );
    Ok(deleted)
}

fn filter_global_rules(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    let stored: Option<String> = transaction
        .query_row(
            "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
            params![STATE_SCOPE_GLOBAL, PERMISSION_RULES_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let Some(kept) = stored.as_deref().and_then(without_remote_rules) else {
        return Ok(());
    };
    transaction.execute(
        "UPDATE state SET value = ?3 WHERE scope = ?1 AND key = ?2",
        params![STATE_SCOPE_GLOBAL, PERMISSION_RULES_KEY, kept],
    )?;
    Ok(())
}

fn filter_session_rules(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    let path = format!("$.{PERMISSION_METADATA_KEY}");
    let mut select = transaction.prepare(
        "SELECT id, metadata -> ?1 FROM sessions \
         WHERE id > ?2 AND metadata -> ?1 IS NOT NULL ORDER BY id LIMIT ?3",
    )?;
    let mut after = Vec::new();
    let mut changed = 0;
    loop {
        let page = select
            .query_map(params![path, after, RULES_PAGE], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let Some((last, _)) = page.last() else {
            break;
        };
        after = last.clone();
        for (id, rules) in &page {
            let Some(kept) = without_remote_rules(rules) else {
                continue;
            };
            transaction.execute(
                "UPDATE sessions SET metadata = json_set(metadata, ?2, json(?3)), \
                 logical_bytes = logical_bytes - length(CAST(metadata AS BLOB)) \
                 + length(CAST(json_set(metadata, ?2, json(?3)) AS BLOB)) WHERE id = ?1",
                params![id, path, kept],
            )?;
            changed += 1;
        }
    }
    tracing::info!(
        sessions = changed,
        "dropped remote workspace rules from session permissions"
    );
    Ok(())
}

/// The rule records left once every one that names a remote workspace is
/// dropped whole, or `None` when none does. An unreadable list is left for the
/// permission loader to report.
fn without_remote_rules(rules: &str) -> Option<String> {
    let Ok(Value::Array(records)) = serde_json::from_str::<Value>(rules) else {
        return None;
    };
    let count = records.len();
    let kept: Vec<Value> = records
        .into_iter()
        .filter(|record| !names_a_remote_workspace(&record["rule"]))
        .collect();
    (kept.len() != count).then(|| Value::Array(kept).to_string())
}

fn names_a_remote_workspace(rule: &Value) -> bool {
    let named =
        |value: &Value, names: &[&str]| value.as_str().is_some_and(|name| names.contains(&name));
    let remote_selector = |selector: &Value| named(&selector["match"], &REMOTE_SELECTORS);
    named(&rule["subject"]["kind"], &REMOTE_SUBJECTS)
        || rule["executor"] == REMOTE_EXECUTOR
        || rule["resources"].as_array().is_some_and(|resources| {
            resources.iter().any(|resource| {
                named(&resource["kind"]["kind"], &REMOTE_RESOURCE_KINDS)
                    || remote_selector(&resource["selector"])
                    || resource["attributes"]
                        .as_object()
                        .is_some_and(|attributes| attributes.values().any(remote_selector))
            })
        })
}
