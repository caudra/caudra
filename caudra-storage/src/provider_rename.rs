//! A custom provider's slug renamed in the persistent state: every row and
//! stored choice that names it, the log that maps each slug a rename gave up
//! to the one that took its place, and the record a rename keeps on disk
//! until every step is done.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use rusqlite::{OptionalExtension, Transaction, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::{AUTH_FILE_MODE, now_millis, read_private_credential, save_auth};
use crate::model::{FAVORITES, PSTACK_ROLES, PURPOSES, RECENT, SELECTED, SELECTED_BY_MODE};
use crate::provider_accounts::{
    ACTIVE_PROVIDER_ACCOUNT_SELECTIONS, merge_usage, provider_accounts_root, validate_provider_slug,
};
use crate::sessions::{RuntimeRetry, SessionDatabase, SessionError};
use crate::spaces::limits::{ACCOUNT_SEPARATOR, PROVIDER_ACCOUNTS};
use crate::spaces::rewrite_limits;
use crate::state::{self, SCOPE_GLOBAL, StateKey};
use crate::thinking::SELECTED_BY_MODEL;
use crate::{StateClass, StateDir, StorageError, atomic_write_permissions, sync_parent_dir};

/// Beside the provider directories, where no listing takes it for one.
const PENDING_FILE: &str = "provider-renaming.json";
/// Beside [`PENDING_FILE`]: a number that moves after each change of the
/// rename log commits, which a process that cached the log reads cheaply.
const GENERATION_FILE: &str = "provider-renames.generation";
const MAX_PENDING_BYTES: usize = 4 * 1024;
const LOG_OPERATION: &str = "provider_rename_log";
const READ_OPERATION: &str = "provider_history_read";
const MOVE_OPERATION: &str = "provider_rename";
const SPEC_SEPARATOR: &str = "/";
/// Matches each part of the limits that names models by spec.
const MODEL_KINDS: &str = "models.*";
/// Who changed the limits that name a renamed provider or account.
pub(crate) const RENAME_ACTOR: &str = "providers";
/// Each slug a rename gave up, and the slug that took its place.
pub const RENAMED: StateKey = StateKey {
    name: "providers.renamed",
    class: StateClass::Persistent,
};
/// Tables whose `provider` column holds a provider's slug, besides the
/// usage ledger, whose spend adds up rather than moves.
const PROVIDER_TABLES: [&str; 11] = [
    "provider_account_health",
    "provider_account_switches",
    "inference_attempts",
    "cache_warm_episodes",
    "cache_hit_baseline",
    "efficiency_tasks",
    "efficiency_turn_models",
    "speed_endpoints",
    "speed_resets",
    "token_calibration",
    "turn_totals",
];
const USAGE_LEDGER: &str = "usage_ledger";
const PROVIDER_COLUMN: &str = "provider";
/// `(table, column)` pairs that hold a whole `provider/model` spec.
const SPEC_COLUMNS: [(&str, &str); 9] = [
    ("sessions", "model"),
    ("subagents", "model"),
    ("model_usage", "model"),
    ("agent_revisions", "model"),
    ("autopilot_decisions", "model"),
    ("goal_evaluations", "model"),
    ("learning_runs", "model"),
    ("memory_entries", "model"),
    ("memory_nodes", "model"),
];
/// `(table, column, path)` of JSON columns that hold a spec at `path`.
const JSON_SPECS: [(&str, &str, &str); 1] = [("subagent_streams", "task_spec", "$.model")];
/// State rows whose JSON names models by spec, as strings or object keys.
const SPEC_STATE: [StateKey; 7] = [
    SELECTED,
    SELECTED_BY_MODE,
    RECENT,
    FAVORITES,
    PURPOSES,
    SELECTED_BY_MODEL,
    PSTACK_ROLES,
];

/// A rename of a custom provider that began and has not finished every step,
/// kept on disk so a retry or the next start finishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingProviderRename {
    pub from: String,
    pub to: String,
    /// The variable the provider read its key from by its old slug, which
    /// the rename writes down, since it was set when the rename began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_key_env: Option<String>,
    /// Follows the managing hub's rename of a provider it defines, which
    /// this machine's `providers.toml` holds no definition of.
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_hub: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// Where a slug a rename gave up went, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamedProvider {
    pub to: String,
    pub at_ms: u64,
}

pub type ProviderRenames = BTreeMap<String, RenamedProvider>;

/// What followed a rename in the state database.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderHistoryMoved {
    pub rows: usize,
    pub usage_buckets: usize,
    pub state_rows: usize,
    /// Rows left under the old slug, as the new one already holds a row of
    /// the same key.
    pub kept: usize,
}

fn pending_file(dir: &StateDir) -> PathBuf {
    provider_accounts_root(dir).join(PENDING_FILE)
}

/// Records `rename` before its first change. For a caller holding
/// [`crate::provider_accounts::lock_provider_account_edits`].
pub fn begin_provider_rename(
    dir: &StateDir,
    rename: &PendingProviderRename,
) -> Result<(), StorageError> {
    validate_provider_slug(&rename.from)?;
    validate_provider_slug(&rename.to)?;
    save_auth(&pending_file(dir), rename)
}

pub fn pending_provider_rename(
    dir: &StateDir,
) -> Result<Option<PendingProviderRename>, StorageError> {
    let path = pending_file(dir);
    let Some(data) = read_private_credential(
        &path,
        MAX_PENDING_BYTES,
        StorageError::InvalidProviderAccountRecord,
    )?
    else {
        return Ok(None);
    };
    let rename: PendingProviderRename = serde_json::from_str(&data).map_err(|error| {
        StorageError::InvalidProviderAccountRecord(format!("{}: {error}", path.display()))
    })?;
    validate_provider_slug(&rename.from)?;
    validate_provider_slug(&rename.to)?;
    Ok(Some(rename))
}

pub fn end_provider_rename(dir: &StateDir) -> Result<(), StorageError> {
    let path = pending_file(dir);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => {
            sync_parent_dir(&path);
            Ok(())
        }
    }
}

pub fn read_provider_renames(dir: &StateDir) -> Result<ProviderRenames, StorageError> {
    Ok(state::get(dir, SCOPE_GLOBAL, RENAMED)?.unwrap_or_default())
}

/// What moves each time a change of the rename log commits, `None` before
/// the first. A process keeps the log it read until this moves.
pub fn provider_renames_generation(dir: &StateDir) -> Option<u64> {
    fs::read_to_string(generation_file(dir))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn generation_file(dir: &StateDir) -> PathBuf {
    provider_accounts_root(dir).join(GENERATION_FILE)
}

/// Moves [`provider_renames_generation`] once a change of the log committed.
/// Writers hold the provider account edits lock, so none moves it to the
/// value another just wrote.
fn renames_changed(dir: &StateDir) -> Result<(), StorageError> {
    let path = generation_file(dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let next = provider_renames_generation(dir).map_or(0, |generation| generation.wrapping_add(1));
    atomic_write_permissions(&path, next.to_string().as_bytes(), AUTH_FILE_MODE)
}

/// Logs `from` as renamed to `to`, alone, so `from/<model>` resolves before
/// anything else moved.
pub fn record_provider_rename(dir: &StateDir, from: &str, to: &str) -> Result<(), StorageError> {
    in_transaction(dir, LOG_OPERATION, |transaction| {
        log_rename(transaction, from, to)
    })?;
    renames_changed(dir)
}

/// Takes `from` out of the log, for a rename that stopped before its first
/// change outside the database.
pub fn forget_provider_rename(dir: &StateDir, from: &str) -> Result<(), StorageError> {
    let forgot = in_transaction(dir, LOG_OPERATION, |transaction| {
        let mut renames: ProviderRenames = read_state(transaction, RENAMED)?.unwrap_or_default();
        let forgot = renames.remove(from).is_some();
        if forgot {
            write_state(transaction, RENAMED, &renames)?;
        }
        Ok(forgot)
    })?;
    if forgot {
        renames_changed(dir)?;
    }
    Ok(())
}

/// Whether any row the state database keeps names `slug`.
pub fn provider_history_exists(dir: &StateDir, slug: &str) -> Result<bool, StorageError> {
    let prefix = spec_prefix(slug);
    in_transaction(dir, READ_OPERATION, |transaction| {
        for table in PROVIDER_TABLES.into_iter().chain([USAGE_LEDGER]) {
            let named: bool = transaction.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {PROVIDER_COLUMN} = ?1)"),
                params![slug],
                |row| row.get(0),
            )?;
            if named {
                return Ok(true);
            }
        }
        for (table, column) in SPEC_COLUMNS {
            let named: bool = transaction.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM {table} WHERE substr({column}, 1, length(?1)) = ?1)"
                ),
                params![prefix],
                |row| row.get(0),
            )?;
            if named {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

/// Moves every row and stored model choice that names `from` to `to`, and
/// logs the rename, in one transaction that retries only while another
/// writer holds the database. A row whose key `to` already holds stays
/// under `from`, and spend adds up with the spend already under `to`. A
/// second run moves nothing.
pub fn rename_provider_history(
    dir: &StateDir,
    from: &str,
    to: &str,
) -> Result<ProviderHistoryMoved, StorageError> {
    let moved = in_transaction(dir, MOVE_OPERATION, |transaction| {
        move_rows(transaction, from, to)
    })?;
    renames_changed(dir)?;
    Ok(moved)
}

fn in_transaction<T>(
    dir: &StateDir,
    operation: &'static str,
    write: impl FnMut(&Transaction<'_>) -> Result<T, SessionError>,
) -> Result<T, StorageError> {
    let database = SessionDatabase::open_state(&dir.for_class(StateClass::Persistent))?;
    let not_cancelled = || false;
    let retry = RuntimeRetry::new(None, &not_cancelled);
    Ok(database.runtime_transaction(&retry, operation, None, write)?)
}

fn spec_prefix(slug: &str) -> String {
    format!("{slug}{SPEC_SEPARATOR}")
}

fn move_rows(
    transaction: &Transaction<'_>,
    from: &str,
    to: &str,
) -> Result<ProviderHistoryMoved, SessionError> {
    let mut moved = ProviderHistoryMoved {
        usage_buckets: merge_usage(transaction, (from, to), None, None)?,
        ..ProviderHistoryMoved::default()
    };
    for table in PROVIDER_TABLES {
        moved.rows += transaction.execute(
            &format!(
                "UPDATE OR IGNORE {table} SET {PROVIDER_COLUMN} = ?2 WHERE {PROVIDER_COLUMN} = ?1"
            ),
            params![from, to],
        )?;
        moved.kept += transaction.query_row(
            &format!("SELECT count(*) FROM {table} WHERE {PROVIDER_COLUMN} = ?1"),
            params![from],
            |row| row.get::<_, i64>(0),
        )? as usize;
    }
    let (old, new) = (spec_prefix(from), spec_prefix(to));
    for (table, column) in SPEC_COLUMNS {
        moved.rows += transaction.execute(
            &format!(
                "UPDATE OR IGNORE {table} SET {column} = ?2 || substr({column}, length(?1) + 1) \
                 WHERE substr({column}, 1, length(?1)) = ?1"
            ),
            params![old, new],
        )?;
    }
    for (table, column, path) in JSON_SPECS {
        moved.rows += transaction.execute(
            &format!(
                "UPDATE {table} SET {column} = json_set({column}, '{path}', \
                     ?2 || substr(json_extract({column}, '{path}'), length(?1) + 1)) \
                 WHERE substr(json_extract({column}, '{path}'), 1, length(?1)) = ?1"
            ),
            params![old, new],
        )?;
    }
    let account_prefix = |slug: &str| format!("{slug}{ACCOUNT_SEPARATOR}");
    for (kind, old, new) in [
        (MODEL_KINDS, &old, &new),
        (
            PROVIDER_ACCOUNTS,
            &account_prefix(from),
            &account_prefix(to),
        ),
    ] {
        moved.rows += transaction.execute(
            "UPDATE OR REPLACE session_uses SET item = ?3 || substr(item, length(?2) + 1) \
             WHERE kind GLOB ?1 AND substr(item, 1, length(?2)) = ?2",
            params![kind, old, new],
        )?;
    }
    moved.rows += rewrite_limits(transaction, RENAME_ACTOR, |limits| {
        limits.rename_provider(from, to)
    })?;
    for key in SPEC_STATE {
        moved.state_rows += rewrite_state(transaction, key, |value| respec(value, &old, &new))?;
    }
    moved.state_rows += rewrite_state(transaction, ACTIVE_PROVIDER_ACCOUNT_SELECTIONS, |value| {
        rekey(value, from, to)
    })?;
    log_rename(transaction, from, to)?;
    Ok(moved)
}

/// Logs `from` as renamed to `to`: every slug renamed to `from` before now
/// names `to`, and `to` is no longer a slug a rename gave up.
fn log_rename(transaction: &Transaction<'_>, from: &str, to: &str) -> Result<(), SessionError> {
    let mut renames: ProviderRenames = read_state(transaction, RENAMED)?.unwrap_or_default();
    for renamed in renames.values_mut().filter(|renamed| renamed.to == from) {
        renamed.to = to.to_owned();
    }
    renames.insert(
        from.to_owned(),
        RenamedProvider {
            to: to.to_owned(),
            at_ms: now_millis(),
        },
    );
    renames.remove(to);
    write_state(transaction, RENAMED, &renames)
}

/// Rewrites `key`'s row in every scope where `change` changed it, and answers
/// how many rows changed.
fn rewrite_state(
    transaction: &Transaction<'_>,
    key: StateKey,
    change: impl Fn(&mut Value) -> bool,
) -> Result<usize, SessionError> {
    let rows: Vec<(String, String)> = transaction
        .prepare("SELECT scope, value FROM state WHERE key = ?1")?
        .query_map([key.name], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut changed = 0;
    for (scope, stored) in rows {
        let mut value: Value = serde_json::from_str(&stored).map_err(StorageError::from)?;
        if change(&mut value) {
            transaction.execute(
                "UPDATE state SET value = ?1, updated_at = unixepoch() WHERE scope = ?2 AND key = ?3",
                params![value.to_string(), scope, key.name],
            )?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// Gives every string and object key that starts with `old` the prefix
/// `new` in its place. A key whose new spelling is already taken keeps the
/// value written under it.
fn respec(value: &mut Value, old: &str, new: &str) -> bool {
    match value {
        Value::String(text) => match text.strip_prefix(old) {
            Some(model) => {
                *text = format!("{new}{model}");
                true
            }
            None => false,
        },
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |changed, item| respec(item, old, new) | changed),
        Value::Object(fields) => {
            let mut changed = fields
                .values_mut()
                .fold(false, |changed, field| respec(field, old, new) | changed);
            let named: Vec<String> = fields
                .keys()
                .filter(|key| key.starts_with(old))
                .cloned()
                .collect();
            for key in named {
                if let Some(field) = fields.remove(&key) {
                    fields
                        .entry(format!("{new}{}", &key[old.len()..]))
                        .or_insert(field);
                    changed = true;
                }
            }
            changed
        }
        _ => false,
    }
}

/// Moves the field `from` of an object to `to`, unless `to` holds one.
fn rekey(value: &mut Value, from: &str, to: &str) -> bool {
    let Some(fields) = value.as_object_mut() else {
        return false;
    };
    if fields.contains_key(to) {
        return false;
    }
    match fields.remove(from) {
        Some(field) => {
            fields.insert(to.to_owned(), field);
            true
        }
        None => false,
    }
}

pub(crate) fn read_state<T: DeserializeOwned>(
    transaction: &Transaction<'_>,
    key: StateKey,
) -> Result<Option<T>, SessionError> {
    transaction
        .query_row(
            "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
            params![SCOPE_GLOBAL, key.name],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|stored| {
            serde_json::from_str(&stored).map_err(|error| StorageError::from(error).into())
        })
        .transpose()
}

pub(crate) fn write_state(
    transaction: &Transaction<'_>,
    key: StateKey,
    value: &impl Serialize,
) -> Result<(), SessionError> {
    let value = serde_json::to_string(value).map_err(StorageError::from)?;
    transaction.execute(
        "INSERT INTO state (scope, key, value, updated_at) VALUES (?1, ?2, ?3, unixepoch()) \
         ON CONFLICT(scope, key) DO UPDATE SET \
             value = excluded.value, updated_at = excluded.updated_at",
        params![SCOPE_GLOBAL, key.name, value],
    )?;
    Ok(())
}

pub(crate) fn delete_state(
    transaction: &Transaction<'_>,
    key: StateKey,
) -> Result<(), SessionError> {
    transaction.execute(
        "DELETE FROM state WHERE scope = ?1 AND key = ?2",
        params![SCOPE_GLOBAL, key.name],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rusqlite::Connection;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::provider_accounts::rename_provider_account_history;
    use crate::sessions::{ItemUse, SESSIONS_DB_FILE, Session};
    use crate::spaces::GENERAL;
    use crate::spaces::limits::ItemSet;
    use crate::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};

    const FROM: &str = "ninfer-4090";
    const TO: &str = "ninfer";
    const OTHER: &str = "anthropic";
    /// A provider whose name starts like [`FROM`].
    const ALIKE: &str = "ninfer-4090-b";
    const WORK: &str = "work";
    const TEAM: &str = "team";
    const CHAT_MODELS: &str = "models.chat";
    const MODEL: &str = "qwen3";
    const CWD: &str = "/project";
    const INPUT: u64 = 100;
    const MOVED: &str = "every row naming the old slug must name the new one";
    const KEPT: &str = "rows of other providers must stay as they were";
    const UNCOVERED: &str =
        "a column that can name a provider must be renamed or listed as left out";
    /// Columns that look like they name a provider but do not hold its slug.
    const LEFT_OUT: [(&str, &str); 22] = [
        ("usage_ledger", "model"),
        ("inference_attempts", "model"),
        ("usage_ledger", "provider_account"),
        ("cache_warm_episodes", "provider_account"),
        ("memory_transfers", "to_scope"),
        ("memory_transfers", "to_seq"),
        ("cache_hit_baseline", "model"),
        ("cache_warm_episodes", "model"),
        ("efficiency_tasks", "model"),
        ("efficiency_turn_models", "model"),
        ("speed_endpoints", "model"),
        ("speed_resets", "model"),
        ("token_calibration", "model"),
        ("turn_totals", "model"),
        ("decisions", "model"),
        ("memory_placement_jobs", "spec"),
        ("learning_runs", "from_ms"),
        ("memory_transfers", "from_scope"),
        ("memory_transfers", "from_seq"),
        ("provider_account_switches", "from_provider_account"),
        ("provider_account_switches", "to_provider_account"),
        ("provider_account_health", "provider_account"),
    ];

    type TestSession = Session<Value, Value, Value>;

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        SessionDatabase::open(&dir).unwrap();
        (temp, dir)
    }

    fn connection(dir: &StateDir) -> Connection {
        Connection::open(dir.path().join(SESSIONS_DB_FILE)).unwrap()
    }

    fn spec(provider: &str) -> String {
        format!("{provider}/{MODEL}")
    }

    /// One session, one usage bucket, one calibration, one stored choice of
    /// each kind and one blocked model for every provider.
    fn record(dir: &StateDir, providers: &[&str]) {
        let mut database = SessionDatabase::open(dir).unwrap();
        let ledger = UsageLedger::open(dir).unwrap();
        let connection = connection(dir);
        for provider in providers {
            database
                .save(&TestSession::new(&spec(provider), CWD), None)
                .unwrap();
            ledger
                .record(&TurnUsage {
                    provider: (*provider).into(),
                    provider_account: String::new(),
                    model: MODEL.into(),
                    cwd: CWD.into(),
                    purpose: LedgerPurpose::Chat,
                    input: INPUT,
                    output: 0,
                    cache_creation: 0,
                    cache_read: 0,
                    cost: None,
                    subscription: false,
                })
                .unwrap();
            connection
                .execute(
                    "INSERT INTO token_calibration (provider, model, ratio, weight, samples, updated_at) \
                     VALUES (?1, ?2, 1.0, 1.0, 1, 0)",
                    params![provider, MODEL],
                )
                .unwrap();
        }
        let specs: Vec<String> = providers.iter().map(|provider| spec(provider)).collect();
        database
            .spaces()
            .update(GENERAL, None, RENAME_ACTOR, |general| {
                general.limits.models.chat = Some(ItemSet::Except(specs.iter().cloned().collect()));
            })
            .unwrap();
        state::set(dir, SCOPE_GLOBAL, FAVORITES, &specs).unwrap();
        state::set(
            dir,
            SCOPE_GLOBAL,
            SELECTED_BY_MODE,
            &json!({"plan": specs[0], "build": specs[0]}),
        )
        .unwrap();
        let levels: BTreeMap<&String, Value> = specs
            .iter()
            .map(|spec| (spec, json!({"kind": "effort", "level": "high"})))
            .collect();
        state::set(dir, SCOPE_GLOBAL, SELECTED_BY_MODEL, &levels).unwrap();
        let pins: BTreeMap<&str, &str> = providers
            .iter()
            .map(|provider| (*provider, "work"))
            .collect();
        state::set(dir, SCOPE_GLOBAL, ACTIVE_PROVIDER_ACCOUNT_SELECTIONS, &pins).unwrap();
        state::set(
            dir,
            SCOPE_GLOBAL,
            PURPOSES,
            &json!({"fast": {"kind": "exact", "value": specs[0]}}),
        )
        .unwrap();
    }

    /// Every provider each table and stored choice names, as `(table, provider)`.
    fn named(dir: &StateDir) -> BTreeSet<(String, String)> {
        let connection = connection(dir);
        let mut named = BTreeSet::new();
        for (table, sql) in [
            ("sessions", "SELECT model FROM sessions"),
            ("usage", "SELECT provider FROM usage_ledger"),
            ("calibration", "SELECT provider FROM token_calibration"),
            (
                "limits",
                "SELECT value FROM spaces, json_each(limits, '$.models.chat.except')",
            ),
        ] {
            let mut statement = connection.prepare(sql).unwrap();
            for value in statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
            {
                let value = value.unwrap();
                let provider = value.split(SPEC_SEPARATOR).next().unwrap().to_owned();
                named.insert((table.to_owned(), provider));
            }
        }
        for key in [
            FAVORITES,
            SELECTED_BY_MODE,
            SELECTED_BY_MODEL,
            PURPOSES,
            ACTIVE_PROVIDER_ACCOUNT_SELECTIONS,
        ] {
            let value: Value = state::get(dir, SCOPE_GLOBAL, key).unwrap().unwrap();
            for provider in [FROM, TO, OTHER] {
                if value.to_string().contains(&format!("\"{provider}")) {
                    named.insert((key.name.to_owned(), provider.to_owned()));
                }
            }
        }
        named
    }

    fn of(named: &BTreeSet<(String, String)>, provider: &str) -> BTreeSet<String> {
        named
            .iter()
            .filter(|(_, named)| named == provider)
            .map(|(table, _)| table.clone())
            .collect()
    }

    #[test]
    fn every_row_and_choice_follows_the_rename() {
        let (_temp, dir) = state_dir();
        record(&dir, &[FROM, OTHER]);
        let before = named(&dir);

        let moved = rename_provider_history(&dir, FROM, TO).unwrap();

        let after = named(&dir);
        assert!(of(&after, FROM).is_empty(), "{MOVED}: {after:?}");
        assert_eq!(of(&after, TO), of(&before, FROM), "{MOVED}");
        assert_eq!(of(&after, OTHER), of(&before, OTHER), "{KEPT}");
        assert_eq!(moved.usage_buckets, 1);
        assert_eq!(moved.kept, 0);
        assert_eq!(read_provider_renames(&dir).unwrap()[FROM].to, TO);
    }

    #[test]
    fn a_second_run_moves_nothing() {
        let (_temp, dir) = state_dir();
        record(&dir, &[FROM]);
        rename_provider_history(&dir, FROM, TO).unwrap();
        let settled = named(&dir);

        let moved = rename_provider_history(&dir, FROM, TO).unwrap();

        assert_eq!(moved, ProviderHistoryMoved::default());
        assert_eq!(named(&dir), settled);
    }

    fn account(provider: &str, name: &str) -> ItemUse {
        ItemUse {
            kind: PROVIDER_ACCOUNTS.into(),
            item: format!("{provider}{ACCOUNT_SEPARATOR}{name}"),
            blocked_by: None,
        }
    }

    fn refused_model(provider: &str) -> ItemUse {
        ItemUse {
            kind: CHAT_MODELS.into(),
            item: spec(provider),
            blocked_by: Some(GENERAL),
        }
    }

    fn rename_provider(dir: &StateDir) {
        rename_provider_history(dir, FROM, TO).unwrap();
    }

    fn rename_account(dir: &StateDir) {
        rename_provider_account_history(dir, FROM, WORK, TEAM, &|_, _| None).unwrap();
    }

    #[test_case(rename_provider, account(TO, WORK), refused_model(TO) ; "a_provider")]
    #[test_case(rename_account, account(FROM, TEAM), refused_model(FROM) ; "an_account")]
    fn renamed_accounts_keep_their_uses(rename: fn(&StateDir), renamed: ItemUse, refused: ItemUse) {
        let (_temp, dir) = state_dir();
        let mut database = SessionDatabase::open(&dir).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        let [other, alike] = [OTHER, ALIKE].map(|provider| account(provider, WORK));
        for used in [
            account(FROM, WORK),
            refused_model(FROM),
            renamed.clone(),
            other.clone(),
            alike.clone(),
        ] {
            session.add_use(used);
        }
        database.save(&session, None).unwrap();

        rename(&dir);

        let loaded: TestSession = database.load(session.id).unwrap();
        assert_eq!(
            loaded.uses(),
            &BTreeSet::from([renamed, refused, other, alike]),
            "{MOVED}"
        );
    }

    #[test_case(FROM, true ; "a_provider_with_rows")]
    #[test_case(TO, false ; "a_provider_without")]
    fn history_tells_a_slug_in_use(slug: &str, exists: bool) {
        let (_temp, dir) = state_dir();
        record(&dir, &[FROM]);
        assert_eq!(provider_history_exists(&dir, slug).unwrap(), exists);
    }

    #[test]
    fn the_log_follows_each_rename_and_frees_a_slug_taken_again() {
        let (_temp, dir) = state_dir();
        let last = "ninfer-5090";

        record_provider_rename(&dir, FROM, TO).unwrap();
        record_provider_rename(&dir, TO, last).unwrap();
        let chained = read_provider_renames(&dir).unwrap();
        record_provider_rename(&dir, last, FROM).unwrap();
        let back = read_provider_renames(&dir).unwrap();
        forget_provider_rename(&dir, last).unwrap();

        let to = |renames: &ProviderRenames| -> BTreeMap<String, String> {
            renames
                .iter()
                .map(|(from, renamed)| (from.clone(), renamed.to.clone()))
                .collect()
        };
        assert_eq!(
            to(&chained),
            BTreeMap::from([(FROM.into(), last.into()), (TO.into(), last.into())])
        );
        assert_eq!(
            to(&back),
            BTreeMap::from([(TO.into(), FROM.into()), (last.into(), FROM.into())])
        );
        assert_eq!(
            to(&read_provider_renames(&dir).unwrap()),
            BTreeMap::from([(TO.into(), FROM.into())])
        );
    }

    #[test]
    fn a_pending_rename_lasts_until_it_ends() {
        let (_temp, dir) = state_dir();
        let pending = PendingProviderRename {
            from: FROM.into(),
            to: TO.into(),
            kept_key_env: Some("NINFER_4090_API_KEY".into()),
            from_hub: false,
        };

        begin_provider_rename(&dir, &pending).unwrap();
        let read = pending_provider_rename(&dir).unwrap();
        end_provider_rename(&dir).unwrap();

        assert_eq!(read, Some(pending));
        assert_eq!(pending_provider_rename(&dir).unwrap(), None);
    }

    #[test]
    fn every_column_that_can_name_a_provider_is_renamed_or_left_out() {
        let (_temp, dir) = state_dir();
        let connection = connection(&dir);
        let tables: Vec<String> = connection
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut schema = BTreeSet::new();
        for table in &tables {
            let mut statement = connection
                .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .unwrap();
            for column in statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
            {
                schema.insert((table.clone(), column.unwrap()));
            }
        }
        let looks_named = |column: &str| {
            column == PROVIDER_COLUMN
                || column == "model"
                || column.ends_with("_model")
                || column.contains("spec")
                || column.contains(PROVIDER_COLUMN)
                || column.starts_with("from_")
                || column.starts_with("to_")
        };
        let covered: BTreeSet<(String, String)> = PROVIDER_TABLES
            .into_iter()
            .chain([USAGE_LEDGER])
            .map(|table| (table, PROVIDER_COLUMN))
            .chain(SPEC_COLUMNS)
            .chain(JSON_SPECS.map(|(table, column, _)| (table, column)))
            .chain(LEFT_OUT)
            .map(|(table, column)| (table.to_owned(), column.to_owned()))
            .collect();
        let candidates: BTreeSet<(String, String)> = schema
            .iter()
            .filter(|(_, column)| looks_named(column))
            .cloned()
            .collect();

        assert_eq!(
            candidates.difference(&covered).collect::<Vec<_>>(),
            Vec::<&(String, String)>::new(),
            "{UNCOVERED}"
        );
        assert_eq!(
            covered.difference(&schema).collect::<Vec<_>>(),
            Vec::<&(String, String)>::new(),
            "every listed column must exist"
        );
    }
}
