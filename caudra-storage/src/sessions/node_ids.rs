//! Schema 73: link nodes and hubs go by `node_` ids, made from the first half
//! of the key digest their legacy ids spelled whole. Every column and hub
//! selection that held a legacy id names the same node by its new one. A
//! value that is no legacy id, such as `self` or a label, stays as it is.

use rusqlite::{Transaction, params};
use serde_json::Value;

use super::{STATE_SCOPE_GLOBAL, SessionError};
use crate::id::{Node, canonical_id};

pub(super) const VERSION: i64 = 73;
/// Each column that names a node or a hub.
const NODE_COLUMNS: [(&str, &str); 10] = [
    ("agents", "node"),
    ("agents", "origin_hub"),
    ("messages", "sender_node"),
    ("commissions", "live_node"),
    ("spend_owed", "node"),
    ("memory_sync_members", "node"),
    ("memory_sync_applied", "node"),
    ("memory_sync_floors", "node"),
    ("memory_sync_accepted", "hub"),
    ("memory_sync_offers", "hub"),
];
/// How a selection of a credential or endpoint a hub lends is spelled:
/// `hub:<hub>/<name>`.
const HUB_SELECTION_PREFIX: &str = "hub:";
const HUB_SELECTION_SEPARATOR: char = '/';

pub(super) fn rename_stored(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    let mut rows = 0;
    for (table, column) in NODE_COLUMNS {
        let stored = transaction
            .prepare(&format!(
                "SELECT DISTINCT {column} FROM {table} WHERE {column} IS NOT NULL"
            ))?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut update = transaction.prepare(&format!(
            "UPDATE {table} SET {column} = ?2 WHERE {column} = ?1"
        ))?;
        for legacy in stored {
            let renamed = canonical_id::<Node>(&legacy);
            if renamed != legacy {
                rows += update.execute(params![legacy, renamed])?;
            }
        }
    }
    let selections = rename_hub_selections(transaction)?;
    tracing::info!(rows, selections, "named link nodes by their node ids");
    Ok(())
}

/// Renames the hub of every hub selection a global state row holds, and
/// answers how many rows changed.
fn rename_hub_selections(transaction: &Transaction<'_>) -> Result<usize, SessionError> {
    let rows = transaction
        .prepare("SELECT key, value FROM state WHERE scope = ?1 AND instr(value, ?2) > 0")?
        .query_map(
            params![STATE_SCOPE_GLOBAL, format!("\"{HUB_SELECTION_PREFIX}")],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let mut renamed = 0;
    for (key, value) in rows {
        let Ok(mut value) = serde_json::from_str::<Value>(&value) else {
            continue;
        };
        if rename_selections(&mut value) {
            renamed += transaction.execute(
                "UPDATE state SET value = ?3 WHERE scope = ?1 AND key = ?2",
                params![STATE_SCOPE_GLOBAL, key, value.to_string()],
            )?;
        }
    }
    Ok(renamed)
}

/// Renames the hub of each hub selection in `value`, and answers whether
/// one changed.
fn rename_selections(value: &mut Value) -> bool {
    match value {
        Value::String(text) => renamed_selection(text).is_some_and(|renamed| {
            *text = renamed;
            true
        }),
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |changed, item| rename_selections(item) | changed),
        Value::Object(fields) => fields
            .values_mut()
            .fold(false, |changed, item| rename_selections(item) | changed),
        _ => false,
    }
}

fn renamed_selection(text: &str) -> Option<String> {
    let (hub, name) = text
        .strip_prefix(HUB_SELECTION_PREFIX)?
        .split_once(HUB_SELECTION_SEPARATOR)?;
    let renamed = canonical_id::<Node>(hub);
    (renamed != hub)
        .then(|| format!("{HUB_SELECTION_PREFIX}{renamed}{HUB_SELECTION_SEPARATOR}{name}"))
}
