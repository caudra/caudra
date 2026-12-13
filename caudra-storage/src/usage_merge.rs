//! Moves the usage recorded under one name into another's: a provider's, a
//! provider account's, or a named model endpoint's. It fixes history a
//! rename left under the old name, as renames did before they moved usage.
//! A merge first copies every row it changes, as it was, to a backup under
//! `backups/usage-merge/`, from which [`undo_usage_merge`] puts them back.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::Timestamp;
use rusqlite::types::Value;
use rusqlite::{Connection, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::backups::back_up_usage_merge;
use crate::endpoint_usage::{ENDPOINT_SEPARATOR, UsageClass, merge_model_usage};
use crate::provider_accounts::{merge_usage, validate_provider_slug};
use crate::sessions::{RuntimeRetry, SessionDatabase, SessionError};
use crate::{StateClass, StateDir, StorageError};

const MERGE_OPERATION: &str = "usage_merge";
const PLAN_OPERATION: &str = "usage_merge_plan";
const UNDO_OPERATION: &str = "usage_merge_undo";
const BACKUP_VERSION: u32 = 1;
/// Between the provider or endpoint and the model in a session's per-model
/// usage, as in `anthropic/claude`.
const MODEL_SEPARATOR: char = '/';
const PROVIDER_KIND: &str = "provider";
const ACCOUNT_KIND: &str = "provider account";

/// What recorded usage is filed under, written as `PROVIDER`,
/// `PROVIDER:ACCOUNT`, or `decisions:NAME`, `embeddings:NAME` or
/// `images:NAME` for a named model endpoint. No provider takes a class's
/// name as its slug, so the class tells an endpoint from an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageSubject {
    Provider(String),
    ProviderAccount { provider: String, name: String },
    Endpoint { class: UsageClass, name: String },
}

impl UsageSubject {
    /// What kind of name this is, as messages call it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Provider(_) => PROVIDER_KIND,
            Self::ProviderAccount { .. } => ACCOUNT_KIND,
            Self::Endpoint { class, .. } => class.noun(),
        }
    }

    /// The provider and account the usage ledger files this name's spend
    /// under.
    fn side(&self) -> Side {
        match self {
            Self::Provider(provider) => Side {
                provider: provider.clone(),
                account: None,
            },
            Self::ProviderAccount { provider, name } => Side {
                provider: provider.clone(),
                account: Some(name.clone()),
            },
            Self::Endpoint { class, name } => Side {
                provider: class.usage_provider(name),
                account: None,
            },
        }
    }

    /// The tables this kind of name has rows in, each with the columns that
    /// name it.
    fn tables(&self) -> &'static [(&'static Table, Binding)] {
        match self {
            Self::Provider(_) => &PROVIDER_TABLES,
            Self::ProviderAccount { .. } => &ACCOUNT_TABLES,
            Self::Endpoint { .. } => &ENDPOINT_TABLES,
        }
    }
}

impl FromStr for UsageSubject {
    type Err = UsageMergeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || UsageMergeError::Subject(text.to_owned());
        let Some((head, name)) = text.split_once(ENDPOINT_SEPARATOR) else {
            if UsageClass::ALL.iter().any(|class| class.prefix() == text) {
                return Err(invalid());
            }
            validate_provider_slug(text).map_err(|_| invalid())?;
            return Ok(Self::Provider(text.to_owned()));
        };
        if name.is_empty() || name.contains([ENDPOINT_SEPARATOR, MODEL_SEPARATOR]) {
            return Err(invalid());
        }
        if let Some((class, name)) = UsageClass::of(text) {
            return Ok(Self::Endpoint {
                class,
                name: name.to_owned(),
            });
        }
        validate_provider_slug(head).map_err(|_| invalid())?;
        Ok(Self::ProviderAccount {
            provider: head.to_owned(),
            name: name.to_owned(),
        })
    }
}

impl fmt::Display for UsageSubject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(provider) => formatter.write_str(provider),
            Self::ProviderAccount { provider, name } => {
                write!(formatter, "{provider}{ENDPOINT_SEPARATOR}{name}")
            }
            Self::Endpoint { class, name } => formatter.write_str(&class.usage_provider(name)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UsageMergeError {
    #[error(
        "`{0}` names no provider, provider account (`PROVIDER:ACCOUNT`), or model endpoint (`decisions:NAME`, `embeddings:NAME`, `images:NAME`)"
    )]
    Subject(String),
    #[error(
        "{from} is a {from_kind} and {into} a {into_kind}: usage merges only into a name of the same kind"
    )]
    Kinds {
        from: String,
        from_kind: &'static str,
        into: String,
        into_kind: &'static str,
    },
    #[error(
        "{from} and {into} are accounts of different providers: an account's usage merges only into another account of its provider"
    )]
    Providers { from: String, into: String },
    #[error("{0} cannot merge into itself")]
    Same(String),
    #[error("no usage is recorded under {0}")]
    Nothing(String),
    #[error("no usage of a model matching `{model}` is recorded under {from}")]
    NothingOfModel { from: String, model: String },
    #[error("the usage merge backup {path} cannot be restored: {reason}")]
    Backup { path: PathBuf, reason: String },
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<SessionError> for UsageMergeError {
    fn from(error: SessionError) -> Self {
        Self::Storage(error.into())
    }
}

/// A merge of the usage recorded under `from` into `into`, of every model
/// or of the models the glob `model` matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageMerge {
    from: UsageSubject,
    into: UsageSubject,
    model: Option<String>,
}

/// What a merge moved, or would move, from one table.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TableMoved {
    pub table: String,
    pub rows: u64,
    pub tokens: u64,
    pub cost: f64,
    pub turns: u64,
}

/// What a merge moved, or would move, with the backup it took.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageMerged {
    pub from: String,
    pub into: String,
    pub model: Option<String>,
    /// Each table with rows to move, in the order the merge moves them.
    pub tables: Vec<TableMoved>,
    /// Where the rows the merge changed were copied first, `None` for a dry
    /// run or an undo.
    pub backup: Option<PathBuf>,
}

impl UsageMerged {
    pub fn rows(&self) -> u64 {
        self.tables.iter().map(|table| table.rows).sum()
    }
}

impl UsageMerge {
    /// Refuses a merge between names of different kinds, between accounts
    /// of different providers, and of a name into itself.
    pub fn new(
        from: UsageSubject,
        into: UsageSubject,
        model: Option<String>,
    ) -> Result<Self, UsageMergeError> {
        if from == into {
            return Err(UsageMergeError::Same(from.to_string()));
        }
        if from.kind() != into.kind() {
            return Err(UsageMergeError::Kinds {
                from: from.to_string(),
                from_kind: from.kind(),
                into: into.to_string(),
                into_kind: into.kind(),
            });
        }
        if let (
            UsageSubject::ProviderAccount { provider, .. },
            UsageSubject::ProviderAccount {
                provider: into_provider,
                ..
            },
        ) = (&from, &into)
            && provider != into_provider
        {
            return Err(UsageMergeError::Providers {
                from: from.to_string(),
                into: into.to_string(),
            });
        }
        Ok(Self {
            from,
            into,
            model: model.filter(|model| !model.is_empty()),
        })
    }

    /// What the merge would move, changing nothing.
    pub fn plan(&self, dir: &StateDir) -> Result<UsageMerged, UsageMergeError> {
        in_transaction(dir, PLAN_OPERATION, |transaction| {
            Ok(self
                .planned(transaction)?
                .map(|planned| self.merged(&planned, None)))
        })?
    }

    /// Copies every row the merge changes to a backup, then moves the usage,
    /// in one transaction that retries only while another writer holds the
    /// database.
    pub fn run(&self, dir: &StateDir) -> Result<UsageMerged, UsageMergeError> {
        let mut written = Vec::new();
        let merged = in_transaction(dir, MERGE_OPERATION, |transaction| {
            let planned = match self.planned(transaction)? {
                Ok(planned) => planned,
                Err(error) => return Ok(Err(error)),
            };
            let backup = self.backup(&planned);
            let contents = serde_json::to_vec(&backup).map_err(StorageError::from)?;
            let path = back_up_usage_merge(dir, &contents, Timestamp::now())?;
            written.push(path.clone());
            self.apply(transaction, &planned)?;
            Ok(Ok(self.merged(&planned, Some(path))))
        })
        .and_then(|merged| merged);
        let kept = merged
            .as_ref()
            .ok()
            .and_then(|merged| merged.backup.as_ref());
        for path in &written {
            if Some(path) != kept {
                let _ = fs::remove_file(path);
            }
        }
        if let Ok(merged) = &merged {
            tracing::info!(
                from = %merged.from,
                into = %merged.into,
                model = merged.model.as_deref(),
                rows = merged.rows(),
                backup = ?merged.backup,
                "merged recorded usage"
            );
        }
        merged
    }

    fn planned(
        &self,
        transaction: &Transaction<'_>,
    ) -> Result<Result<Vec<Planned>, UsageMergeError>, SessionError> {
        let (from, into) = (self.from.side(), self.into.side());
        let mut planned = Vec::new();
        for &(table, binding) in self.from.tables() {
            if self.model.is_some() && !table.model {
                continue;
            }
            let (selection, values) = selection(binding, &from, self.model.as_deref());
            let rows = read(
                transaction,
                &format!("SELECT * FROM {} WHERE {selection}", table.name),
                values,
            )?;
            if rows.rows.is_empty() {
                continue;
            }
            let landed = match table.fold {
                Fold::Sum(_) => landed(transaction, table, binding, &rows, &from, &into)?,
                Fold::Relabel | Fold::Drop => Vec::new(),
            };
            planned.push(Planned {
                table,
                binding,
                rows,
                landed,
            });
        }
        if planned.is_empty() {
            let from = self.from.to_string();
            return Ok(Err(match &self.model {
                Some(model) => UsageMergeError::NothingOfModel {
                    from,
                    model: model.clone(),
                },
                None => UsageMergeError::Nothing(from),
            }));
        }
        Ok(Ok(planned))
    }

    fn apply(
        &self,
        transaction: &Transaction<'_>,
        planned: &[Planned],
    ) -> Result<(), SessionError> {
        let (from, into) = (self.from.side(), self.into.side());
        let model = self.model.as_deref();
        for step in planned {
            let (selection, mut values) = selection(step.binding, &from, model);
            match step.table.fold {
                Fold::Sum(merge) => {
                    merge(transaction, &from, &into, model)?;
                }
                Fold::Relabel => {
                    let (assignments, mut set) = relabel(step.binding, &from, &into);
                    set.append(&mut values);
                    transaction.execute(
                        &format!(
                            "UPDATE {} SET {assignments} WHERE {selection}",
                            step.table.name
                        ),
                        params_from_iter(set),
                    )?;
                }
                Fold::Drop => {
                    transaction.execute(
                        &format!("DELETE FROM {} WHERE {selection}", step.table.name),
                        params_from_iter(values),
                    )?;
                }
            }
        }
        Ok(())
    }

    fn backup(&self, planned: &[Planned]) -> Backup {
        Backup {
            version: BACKUP_VERSION,
            from: self.from.to_string(),
            into: self.into.to_string(),
            model: self.model.clone(),
            tables: planned
                .iter()
                .map(|step| BackedUp {
                    table: step.table.name.to_owned(),
                    columns: step.rows.columns.clone(),
                    rows: step.rows.rows.iter().map(|row| cells(row)).collect(),
                    landed: step
                        .landed
                        .iter()
                        .map(|(key, before)| Landing {
                            key: cells(key),
                            before: before.as_deref().map(cells),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    fn merged(&self, planned: &[Planned], backup: Option<PathBuf>) -> UsageMerged {
        UsageMerged {
            from: self.from.to_string(),
            into: self.into.to_string(),
            model: self.model.clone(),
            tables: planned
                .iter()
                .map(|step| moved(step.table, &step.rows))
                .collect(),
            backup,
        }
    }
}

/// Puts back every row the merge whose backup is at `path` changed, as the
/// backup holds it: spend that landed on rows of the merged-into name
/// comes off them, and the rows under the old name return. Spend recorded
/// on those same rows since the merge is lost, so undo a merge soon after
/// it.
pub fn undo_usage_merge(dir: &StateDir, path: &Path) -> Result<UsageMerged, UsageMergeError> {
    let unreadable = |reason: String| UsageMergeError::Backup {
        path: path.to_owned(),
        reason,
    };
    let backup: Backup = serde_json::from_slice(&fs::read(path).map_err(StorageError::from)?)
        .map_err(|error| unreadable(error.to_string()))?;
    if backup.version != BACKUP_VERSION {
        return Err(unreadable(format!(
            "it has version {}, and this Caudra restores version {BACKUP_VERSION}",
            backup.version
        )));
    }
    let restored = in_transaction(dir, UNDO_OPERATION, |transaction| {
        let mut tables = Vec::new();
        for backed_up in &backup.tables {
            let Some(table) = ALL_TABLES
                .into_iter()
                .find(|table| table.name == backed_up.table)
            else {
                return Ok(Err(unreadable(format!(
                    "it names the table {}, which no merge changes",
                    backed_up.table
                ))));
            };
            if columns(transaction, table.name)? != backed_up.columns {
                return Ok(Err(unreadable(format!(
                    "the columns of {} changed since",
                    table.name
                ))));
            }
            let rows = Rows {
                columns: backed_up.columns.clone(),
                rows: backed_up.rows.iter().map(|row| values(row)).collect(),
            };
            restore(transaction, table, backed_up, &rows)?;
            tables.push(moved(table, &rows));
        }
        Ok(Ok(tables))
    })??;
    tracing::info!(from = %backup.into, into = %backup.from, backup = %path.display(), "undid a usage merge");
    Ok(UsageMerged {
        from: backup.into,
        into: backup.from,
        model: backup.model,
        tables: restored,
        backup: None,
    })
}

/// Every model the usage ledger records spend of under `subject`, sorted.
pub fn recorded_models(
    database: &SessionDatabase,
    subject: &UsageSubject,
) -> Result<Vec<String>, SessionError> {
    let binding = match subject {
        UsageSubject::ProviderAccount { .. } => Binding::Account,
        UsageSubject::Provider(_) | UsageSubject::Endpoint { .. } => Binding::Provider,
    };
    let (selection, values) = selection(binding, &subject.side(), None);
    let rows = read(
        database.connection(),
        &format!(
            "SELECT DISTINCT model FROM {} WHERE {selection} ORDER BY model",
            LEDGER.name
        ),
        values,
    )?;
    Ok(rows
        .rows
        .into_iter()
        .filter_map(|row| match row.into_iter().next() {
            Some(Value::Text(model)) => Some(model),
            _ => None,
        })
        .collect())
}

fn restore(
    transaction: &Transaction<'_>,
    table: &Table,
    backed_up: &BackedUp,
    rows: &Rows,
) -> Result<(), SessionError> {
    let key_selection = key_selection(table);
    let insert = format!(
        "INSERT OR REPLACE INTO {} ({}) VALUES ({})",
        table.name,
        rows.columns.join(", "),
        vec!["?"; rows.columns.len()].join(", ")
    );
    for landing in &backed_up.landed {
        transaction.execute(
            &format!("DELETE FROM {} WHERE {key_selection}", table.name),
            params_from_iter(values(&landing.key)),
        )?;
        if let Some(before) = &landing.before {
            transaction.execute(&insert, params_from_iter(values(before)))?;
        }
    }
    for row in &rows.rows {
        if parent_gone(transaction, table, rows, row)? {
            continue;
        }
        transaction.execute(&insert, params_from_iter(row.iter()))?;
    }
    Ok(())
}

/// Whether the row a restored row belongs to, such as its session, is gone,
/// so the restored row would have nothing to belong to.
fn parent_gone(
    transaction: &Transaction<'_>,
    table: &Table,
    rows: &Rows,
    row: &[Value],
) -> Result<bool, SessionError> {
    let Some(parent) = &table.parent else {
        return Ok(false);
    };
    let Some(value) = rows.cell(row, parent.column) else {
        return Ok(false);
    };
    let exists: bool = transaction.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM {} WHERE {} = ?1)",
            parent.table, parent.key
        ),
        [value],
        |row| row.get(0),
    )?;
    Ok(!exists)
}

fn in_transaction<T>(
    dir: &StateDir,
    operation: &'static str,
    write: impl FnMut(&Transaction<'_>) -> Result<T, SessionError>,
) -> Result<T, UsageMergeError> {
    let database = SessionDatabase::open_state(&dir.for_class(StateClass::Persistent))?;
    let not_cancelled = || false;
    let retry = RuntimeRetry::new(None, &not_cancelled);
    Ok(database.runtime_transaction(&retry, operation, None, write)?)
}

/// The provider and account a name's rows carry, as the usage ledger files
/// them.
struct Side {
    provider: String,
    account: Option<String>,
}

impl Side {
    fn account(&self) -> &str {
        self.account.as_deref().unwrap_or_default()
    }

    /// What a session's per-model usage starts each model's key with.
    fn prefix(&self) -> String {
        format!("{}{MODEL_SEPARATOR}", self.provider)
    }
}

/// Which columns of a table name the merged name.
#[derive(Clone, Copy)]
enum Binding {
    Provider,
    Account,
    /// Either end of a switch between a provider's accounts.
    Switch,
    /// The provider before the model in a `provider/model` key.
    ModelPrefix,
}

type SumMerge = fn(&Transaction<'_>, &Side, &Side, Option<&str>) -> Result<usize, SessionError>;

/// How a table takes a merge.
#[derive(Clone, Copy)]
enum Fold {
    /// Moved rows add their counters into a row already under the new name.
    Sum(SumMerge),
    /// Moved rows only change the name they carry.
    Relabel,
    /// A reading about the old name alone, which says nothing of the new one.
    Drop,
}

/// The row a table's row belongs to, which deleting takes the row with it.
struct Parent {
    column: &'static str,
    table: &'static str,
    key: &'static str,
}

struct Table {
    name: &'static str,
    /// The columns that tell its rows apart.
    key: &'static [&'static str],
    fold: Fold,
    /// Whether it has a `model` column, which a merge of some models
    /// filters by. One without it is left as it is by such a merge.
    model: bool,
    tokens: &'static [&'static str],
    cost: Option<&'static str>,
    turns: &'static [&'static str],
    parent: Option<Parent>,
}

const SESSION_PARENT: Parent = Parent {
    column: "session_id",
    table: "sessions",
    key: "id",
};
const LEDGER_TOKENS: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_creation",
    "cache_read",
];
const EFFICIENCY_TOKENS: [&str; 4] = ["input", "cache_read", "cache_write", "output"];

static LEDGER: Table = Table {
    name: "usage_ledger",
    key: &[
        "bucket_start",
        "provider",
        "provider_account",
        "model",
        "cwd",
        "purpose",
        "ephemeral",
        "subscription",
    ],
    fold: Fold::Sum(merge_ledger),
    model: true,
    tokens: &LEDGER_TOKENS,
    cost: Some("cost"),
    turns: &["priced_turns", "unpriced_turns"],
    parent: None,
};
static MODEL_USAGE: Table = Table {
    name: "model_usage",
    key: &["session_id", "model"],
    fold: Fold::Sum(merge_session_models),
    model: true,
    tokens: &LEDGER_TOKENS,
    cost: Some("cost"),
    turns: &[],
    parent: Some(SESSION_PARENT),
};
static TURN_MODELS: Table = Table {
    name: "efficiency_turn_models",
    key: &[
        "turn",
        "purpose",
        "provider",
        "model",
        "effort",
        "subscription",
    ],
    fold: Fold::Sum(merge_turn_models),
    model: true,
    tokens: &EFFICIENCY_TOKENS,
    cost: Some("cost"),
    turns: &[],
    parent: Some(Parent {
        column: "turn",
        table: "efficiency_turns",
        key: "id",
    }),
};
static TASKS: Table = Table {
    name: "efficiency_tasks",
    key: &["id"],
    fold: Fold::Relabel,
    model: true,
    tokens: &EFFICIENCY_TOKENS,
    cost: Some("cost"),
    turns: &["turns"],
    parent: None,
};
static TURN_TOTALS: Table = Table {
    name: "turn_totals",
    key: &["session_id", "prompt_id"],
    fold: Fold::Relabel,
    model: true,
    tokens: &[
        "input_tokens",
        "output_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ],
    cost: Some("cost_usd"),
    turns: &[],
    parent: Some(SESSION_PARENT),
};
static EPISODES: Table = Table {
    name: "cache_warm_episodes",
    key: &["id"],
    fold: Fold::Relabel,
    model: true,
    tokens: &["input_tokens", "cache_read", "cache_creation"],
    cost: Some("warm_cost"),
    turns: &[],
    parent: None,
};
static SWITCHES: Table = Table {
    name: "provider_account_switches",
    key: &["session_id", "seq"],
    fold: Fold::Relabel,
    model: false,
    tokens: &[],
    cost: None,
    turns: &[],
    parent: Some(SESSION_PARENT),
};
static HEALTH: Table = Table {
    name: "provider_account_health",
    key: &["provider", "provider_account"],
    fold: Fold::Drop,
    model: false,
    tokens: &[],
    cost: None,
    turns: &[],
    parent: None,
};
static ALL_TABLES: [&Table; 8] = [
    &LEDGER,
    &MODEL_USAGE,
    &TURN_MODELS,
    &TASKS,
    &TURN_TOTALS,
    &EPISODES,
    &SWITCHES,
    &HEALTH,
];
static PROVIDER_TABLES: [(&Table, Binding); 8] = [
    (&LEDGER, Binding::Provider),
    (&MODEL_USAGE, Binding::ModelPrefix),
    (&TURN_MODELS, Binding::Provider),
    (&TASKS, Binding::Provider),
    (&TURN_TOTALS, Binding::Provider),
    (&EPISODES, Binding::Provider),
    (&SWITCHES, Binding::Provider),
    (&HEALTH, Binding::Provider),
];
static ACCOUNT_TABLES: [(&Table, Binding); 4] = [
    (&LEDGER, Binding::Account),
    (&EPISODES, Binding::Account),
    (&SWITCHES, Binding::Switch),
    (&HEALTH, Binding::Account),
];
static ENDPOINT_TABLES: [(&Table, Binding); 2] = [
    (&LEDGER, Binding::Provider),
    (&MODEL_USAGE, Binding::ModelPrefix),
];

fn merge_ledger(
    transaction: &Transaction<'_>,
    from: &Side,
    into: &Side,
    model: Option<&str>,
) -> Result<usize, SessionError> {
    merge_usage(
        transaction,
        (&from.provider, &into.provider),
        from.account.as_deref().zip(into.account.as_deref()),
        model,
    )
}

fn merge_session_models(
    transaction: &Transaction<'_>,
    from: &Side,
    into: &Side,
    model: Option<&str>,
) -> Result<usize, SessionError> {
    merge_model_usage(transaction, &from.provider, &into.provider, model)
}

/// Moves each task turn's spend on `from`'s models to `into`, adding it into
/// a row already there.
fn merge_turn_models(
    transaction: &Transaction<'_>,
    from: &Side,
    into: &Side,
    model: Option<&str>,
) -> Result<usize, SessionError> {
    let moved = transaction.execute(
        "INSERT INTO efficiency_turn_models (turn, purpose, provider, model, effort, subscription, \
             steps, input, cache_read, cache_write, output, reasoning, cost, unpriced) \
         SELECT turn, purpose, ?2, model, effort, subscription, steps, input, cache_read, \
             cache_write, output, reasoning, cost, unpriced \
         FROM efficiency_turn_models WHERE provider = ?1 AND (?3 IS NULL OR model GLOB ?3) \
         ON CONFLICT(turn, purpose, provider, model, effort, subscription) DO UPDATE SET \
             steps = steps + excluded.steps, \
             input = input + excluded.input, \
             cache_read = cache_read + excluded.cache_read, \
             cache_write = cache_write + excluded.cache_write, \
             output = output + excluded.output, \
             reasoning = reasoning + excluded.reasoning, \
             cost = cost + excluded.cost, \
             unpriced = unpriced + excluded.unpriced",
        params![from.provider, into.provider, model],
    )?;
    transaction.execute(
        "DELETE FROM efficiency_turn_models WHERE provider = ?1 AND (?2 IS NULL OR model GLOB ?2)",
        params![from.provider, model],
    )?;
    Ok(moved)
}

/// The `WHERE` clause that picks `from`'s rows, of the models `model`
/// matches when given, with its values.
fn selection(binding: Binding, from: &Side, model: Option<&str>) -> (String, Vec<Value>) {
    let text = |text: &str| Value::Text(text.to_owned());
    let (mut clause, mut values) = match binding {
        Binding::Provider => ("provider = ?".to_owned(), vec![text(&from.provider)]),
        Binding::Account => (
            "provider = ? AND provider_account = ?".to_owned(),
            vec![text(&from.provider), text(from.account())],
        ),
        Binding::Switch => (
            "provider = ? AND (from_provider_account = ? OR to_provider_account = ?)".to_owned(),
            vec![
                text(&from.provider),
                text(from.account()),
                text(from.account()),
            ],
        ),
        Binding::ModelPrefix => (
            "substr(model, 1, length(?)) = ?".to_owned(),
            vec![text(&from.prefix()), text(&from.prefix())],
        ),
    };
    if let Some(model) = model {
        match binding {
            Binding::ModelPrefix => {
                clause.push_str(" AND substr(model, length(?) + 1) GLOB ?");
                values.push(text(&from.prefix()));
            }
            Binding::Provider | Binding::Account | Binding::Switch => {
                clause.push_str(" AND model GLOB ?");
            }
        }
        values.push(text(model));
    }
    (clause, values)
}

/// The `SET` clause that gives `from`'s rows `into`'s name, with its values.
fn relabel(binding: Binding, from: &Side, into: &Side) -> (String, Vec<Value>) {
    let text = |text: &str| Value::Text(text.to_owned());
    match binding {
        Binding::Provider => ("provider = ?".to_owned(), vec![text(&into.provider)]),
        Binding::Account => (
            "provider_account = ?".to_owned(),
            vec![text(into.account())],
        ),
        Binding::Switch => (
            "from_provider_account = CASE from_provider_account WHEN ? THEN ? \
                 ELSE from_provider_account END, \
             to_provider_account = CASE to_provider_account WHEN ? THEN ? \
                 ELSE to_provider_account END"
                .to_owned(),
            vec![
                text(from.account()),
                text(into.account()),
                text(from.account()),
                text(into.account()),
            ],
        ),
        Binding::ModelPrefix => (
            "model = ? || substr(model, length(?) + 1)".to_owned(),
            vec![text(&into.prefix()), text(&from.prefix())],
        ),
    }
}

/// `row` under `into`'s name, as the merge leaves it.
fn renamed(binding: Binding, rows: &Rows, row: &[Value], from: &Side, into: &Side) -> Vec<Value> {
    let mut renamed = row.to_vec();
    let mut set = |column: &str, value: String| {
        if let Some(index) = rows.index(column) {
            renamed[index] = Value::Text(value);
        }
    };
    match binding {
        Binding::Provider => set("provider", into.provider.clone()),
        Binding::Account => set("provider_account", into.account().to_owned()),
        Binding::Switch => {
            for column in ["from_provider_account", "to_provider_account"] {
                if rows.cell(row, column) == Some(&Value::Text(from.account().to_owned())) {
                    set(column, into.account().to_owned());
                }
            }
        }
        Binding::ModelPrefix => {
            if let Some(Value::Text(model)) = rows.cell(row, "model")
                && let Some(rest) = model.strip_prefix(&from.prefix())
            {
                set("model", format!("{}{rest}", into.prefix()));
            }
        }
    }
    renamed
}

/// The key of every row the moved `rows` land on, with that row as it was
/// before the merge, `None` where there was none.
fn landed(
    transaction: &Transaction<'_>,
    table: &Table,
    binding: Binding,
    rows: &Rows,
    from: &Side,
    into: &Side,
) -> Result<Vec<Landed>, SessionError> {
    let sql = format!(
        "SELECT * FROM {} WHERE {}",
        table.name,
        key_selection(table)
    );
    let mut landed = BTreeMap::new();
    for row in &rows.rows {
        let renamed = renamed(binding, rows, row, from, into);
        let key: Vec<Value> = table
            .key
            .iter()
            .filter_map(|column| rows.cell(&renamed, column).cloned())
            .collect();
        let sorted = format!("{key:?}");
        if landed.contains_key(&sorted) {
            continue;
        }
        let before = read(transaction, &sql, key.clone())?
            .rows
            .into_iter()
            .next();
        landed.insert(sorted, (key, before));
    }
    Ok(landed.into_values().collect())
}

fn key_selection(table: &Table) -> String {
    table
        .key
        .iter()
        .map(|column| format!("{column} = ?"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn moved(table: &Table, rows: &Rows) -> TableMoved {
    let integer = |row: &[Value], column: &str| match rows.cell(row, column) {
        Some(Value::Integer(value)) => u64::try_from(*value).unwrap_or_default(),
        _ => 0,
    };
    let real = |row: &[Value], column: &str| match rows.cell(row, column) {
        Some(Value::Real(value)) => *value,
        Some(Value::Integer(value)) => *value as f64,
        _ => 0.0,
    };
    let mut moved = TableMoved {
        table: table.name.to_owned(),
        ..TableMoved::default()
    };
    for row in &rows.rows {
        moved.rows += 1;
        moved.tokens += table
            .tokens
            .iter()
            .map(|column| integer(row, column))
            .sum::<u64>();
        moved.cost += table.cost.map_or(0.0, |column| real(row, column));
        moved.turns += table
            .turns
            .iter()
            .map(|column| integer(row, column))
            .sum::<u64>();
    }
    moved
}

/// Rows as a query returned them, with the names of their columns.
struct Rows {
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
}

impl Rows {
    fn index(&self, column: &str) -> Option<usize> {
        self.columns.iter().position(|name| name == column)
    }

    fn cell<'a>(&self, row: &'a [Value], column: &str) -> Option<&'a Value> {
        self.index(column).and_then(|index| row.get(index))
    }
}

fn read(connection: &Connection, sql: &str, values: Vec<Value>) -> Result<Rows, SessionError> {
    let mut statement = connection.prepare(sql)?;
    let columns: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let width = columns.len();
    let rows = statement
        .query_map(params_from_iter(values), |row| {
            (0..width)
                .map(|index| row.get(index))
                .collect::<Result<Vec<Value>, _>>()
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Rows { columns, rows })
}

fn columns(transaction: &Transaction<'_>, table: &str) -> Result<Vec<String>, SessionError> {
    Ok(transaction
        .prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?
        .query_map([table], |row| row.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The key of a row moved spend lands on, with the row as it was before.
type Landed = (Vec<Value>, Option<Vec<Value>>);

struct Planned {
    table: &'static Table,
    binding: Binding,
    rows: Rows,
    landed: Vec<Landed>,
}

/// The rows a merge changed, as they were before it.
#[derive(Serialize, Deserialize)]
struct Backup {
    version: u32,
    from: String,
    into: String,
    model: Option<String>,
    tables: Vec<BackedUp>,
}

#[derive(Serialize, Deserialize)]
struct BackedUp {
    table: String,
    columns: Vec<String>,
    /// The rows under the old name.
    rows: Vec<Vec<Cell>>,
    /// The key of each row moved spend landed on, with the row as it was.
    landed: Vec<Landing>,
}

#[derive(Serialize, Deserialize)]
struct Landing {
    key: Vec<Cell>,
    before: Option<Vec<Cell>>,
}

/// One SQLite value, typed so a restore writes back exactly what was read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Cell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

fn cells(row: &[Value]) -> Vec<Cell> {
    row.iter()
        .map(|value| match value.clone() {
            Value::Null => Cell::Null,
            Value::Integer(value) => Cell::Integer(value),
            Value::Real(value) => Cell::Real(value),
            Value::Text(value) => Cell::Text(value),
            Value::Blob(value) => Cell::Blob(value),
        })
        .collect()
}

fn values(row: &[Cell]) -> Vec<Value> {
    row.iter()
        .map(|cell| match cell.clone() {
            Cell::Null => Value::Null,
            Cell::Integer(value) => Value::Integer(value),
            Cell::Real(value) => Value::Real(value),
            Cell::Text(value) => Value::Text(value),
            Cell::Blob(value) => Value::Blob(value),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::Value as Json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::cache_warming::{CacheWarmEpisode, CacheWarmLedger, EpisodeKind, EpisodeOutcome};
    use crate::provider_account_switches::StoredProviderAccountSwitch;
    use crate::provider_accounts::{StoredProviderAccountHealth, save_provider_account_health};
    use crate::sessions::{SESSIONS_DB_FILE, Session, StoredTokenUsage};
    use crate::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};

    const ANTHROPIC: &str = "anthropic";
    const OPENAI: &str = "openai";
    const OLD_ACCOUNT: &str = "1-anthropic2-bornbyte-com-s-organization";
    const ACCOUNT: &str = "anthropic2";
    const OLD_PROVIDER: &str = "ninfer-4090";
    const PROVIDER: &str = "ninfer";
    const OLD_ENDPOINT: &str = "decisions:decision";
    const ENDPOINT: &str = "decisions:qwen4-35b-a3b";
    const MODEL: &str = "decision-1";
    const OTHER_MODEL: &str = "gpt-6-luna";
    const ACCOUNT_MODEL: &str = "claude-sonnet";
    const CWD: &str = "/project";
    const MODE: &str = "auto";
    const STOP_REASON: &str = "next_request";
    const SUMMARY: &str = "switched";
    const OBSERVED_AT: u64 = 1_767_225_600_000;
    const INPUT: u64 = 100;
    const COST: f64 = 0.25;
    const MOVED: &str = "every row under the old name must move to the new one";
    const MERGED: &str = "spend already under the new name must add up with the spend that moves";
    const KEPT: &str = "rows of other names and models must stay where they were";
    const RESTORED: &str = "an undo must leave every row as it was before the merge";

    type TestSession = Session<Json, Json, Json>;

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        SessionDatabase::open(&dir).unwrap();
        (temp, dir)
    }

    fn subject(text: &str) -> UsageSubject {
        text.parse().unwrap()
    }

    fn merge(from: &str, into: &str, model: Option<&str>) -> UsageMerge {
        UsageMerge::new(subject(from), subject(into), model.map(str::to_owned)).unwrap()
    }

    /// One turn of `model` on `provider`'s `account` in the ledger, in a
    /// session's per-model usage, and in a cache warming episode, with a
    /// quota reading of the account and a switch to it.
    fn record(dir: &StateDir, provider: &str, account: &str, model: &str) {
        UsageLedger::open(dir)
            .unwrap()
            .record(&TurnUsage {
                provider: provider.into(),
                provider_account: account.into(),
                model: model.into(),
                cwd: CWD.into(),
                purpose: LedgerPurpose::Chat,
                input: INPUT,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost: Some(COST),
                subscription: false,
            })
            .unwrap();
        let mut session = TestSession::new(&format!("{provider}/{model}"), CWD);
        session.add_model_usage(
            &format!("{provider}/{model}"),
            LedgerPurpose::Chat,
            StoredTokenUsage {
                input: INPUT,
                cost: Some(COST),
                ..StoredTokenUsage::default()
            },
        );
        let mut database = SessionDatabase::open(dir).unwrap();
        database.save(&session, None).unwrap();
        if account.is_empty() {
            return;
        }
        database
            .insert_provider_account_switches(
                session.id,
                &[StoredProviderAccountSwitch {
                    seq: 0,
                    at_ms: OBSERVED_AT,
                    history_len: 0,
                    provider: provider.into(),
                    from_provider_account: account.into(),
                    to_provider_account: account.into(),
                    summary: SUMMARY.into(),
                }],
            )
            .unwrap();
        save_provider_account_health(
            dir,
            &StoredProviderAccountHealth {
                provider: provider.into(),
                provider_account: account.into(),
                windows: Vec::new(),
                blocked_until: None,
                blocked_reason: None,
                observed_at: OBSERVED_AT,
            },
        )
        .unwrap();
        CacheWarmLedger::open(dir)
            .unwrap()
            .record_episode(&CacheWarmEpisode {
                session_id: String::new(),
                agent: String::new(),
                kind: EpisodeKind::Real,
                mode: MODE.into(),
                provider: provider.into(),
                provider_account: account.into(),
                model: model.into(),
                cwd: CWD.into(),
                started_at: OBSERVED_AT,
                ended_at: OBSERVED_AT,
                gap_ms: None,
                boundary: None,
                prompt_tokens: 0,
                warms: 1,
                input_tokens: u32::try_from(INPUT).unwrap(),
                cache_read: 0,
                cache_creation: 0,
                warm_cost: 0.0,
                subscription: false,
                outcome: EpisodeOutcome::Unused,
                next_cache_read: None,
                saved_tokens: 0,
                saved_cost: 0.0,
                stop_reason: STOP_REASON.into(),
            })
            .unwrap();
    }

    /// Every row of every table a merge can change, as text, sorted.
    fn dump(dir: &StateDir) -> BTreeMap<&'static str, Vec<String>> {
        let connection = Connection::open(dir.path().join(SESSIONS_DB_FILE)).unwrap();
        ALL_TABLES
            .into_iter()
            .map(|table| {
                let mut statement = connection
                    .prepare(&format!("SELECT * FROM {}", table.name))
                    .unwrap();
                let width = statement.column_count();
                let mut rows: Vec<String> = statement
                    .query_map([], |row| {
                        let values = (0..width)
                            .map(|index| row.get::<_, Value>(index))
                            .collect::<Result<Vec<_>, _>>()?;
                        Ok(format!("{values:?}"))
                    })
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                rows.sort();
                (table.name, rows)
            })
            .collect()
    }

    /// `(provider, account, model, input)` of each ledger row, sorted.
    fn ledger(dir: &StateDir) -> Vec<(String, String, String, i64)> {
        let connection = Connection::open(dir.path().join(SESSIONS_DB_FILE)).unwrap();
        connection
            .prepare(
                "SELECT provider, provider_account, model, sum(input_tokens) FROM usage_ledger \
                 GROUP BY 1, 2, 3 ORDER BY 1, 2, 3",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn count(dir: &StateDir, sql: &str) -> i64 {
        Connection::open(dir.path().join(SESSIONS_DB_FILE))
            .unwrap()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    fn input(rows: usize) -> i64 {
        i64::try_from(INPUT).unwrap() * i64::try_from(rows).unwrap()
    }

    #[test_case(ANTHROPIC, PROVIDER_KIND ; "a_provider")]
    #[test_case("anthropic:default", ACCOUNT_KIND ; "an_account")]
    #[test_case(OLD_ENDPOINT, "decision model" ; "a_decision_model")]
    #[test_case("images:chatgpt", "image model" ; "an_image_model")]
    fn a_subject_reads_back_as_written(text: &str, kind: &str) {
        let subject = subject(text);
        assert_eq!(subject.to_string(), text);
        assert_eq!(subject.kind(), kind);
    }

    #[test_case("decisions" ; "a_bare_class")]
    #[test_case("anthropic:" ; "no_account")]
    #[test_case(":default" ; "no_provider")]
    #[test_case("anthropic:a:b" ; "two_separators")]
    #[test_case("decisions:a/b" ; "a_model_separator")]
    #[test_case("../x" ; "a_path")]
    fn a_malformed_subject_is_refused(text: &str) {
        assert!(matches!(
            text.parse::<UsageSubject>(),
            Err(UsageMergeError::Subject(_))
        ));
    }

    #[test_case("anthropic:default", OLD_ENDPOINT ; "an_account_into_an_endpoint")]
    #[test_case(ANTHROPIC, "anthropic:default" ; "a_provider_into_an_account")]
    #[test_case(OLD_ENDPOINT, "images:chatgpt" ; "endpoints_of_two_classes")]
    fn a_merge_across_kinds_is_refused(from: &str, into: &str) {
        let error = UsageMerge::new(subject(from), subject(into), None).unwrap_err();
        assert!(matches!(error, UsageMergeError::Kinds { .. }), "{error}");
    }

    #[test]
    fn an_account_merges_only_within_its_provider_and_never_into_itself() {
        let account = subject("anthropic:default");
        let across = UsageMerge::new(account.clone(), subject("openai:default"), None);
        let itself = UsageMerge::new(account.clone(), account, None);
        assert!(matches!(across, Err(UsageMergeError::Providers { .. })));
        assert!(matches!(itself, Err(UsageMergeError::Same(_))));
    }

    #[test_case(None ; "every_model")]
    #[test_case(Some(OTHER_MODEL) ; "one_model")]
    fn a_merge_of_nothing_is_refused(model: Option<&str>) {
        let (_temp, dir) = state_dir();
        record(&dir, ANTHROPIC, ACCOUNT, MODEL);
        let merge = merge(
            &format!("{ANTHROPIC}:{OLD_ACCOUNT}"),
            &format!("{ANTHROPIC}:{ACCOUNT}"),
            None,
        );
        let merge = UsageMerge {
            model: model.map(str::to_owned),
            ..merge
        };
        let error = merge.run(&dir).unwrap_err();
        assert!(
            matches!(
                (&error, model),
                (UsageMergeError::Nothing(_), None)
                    | (UsageMergeError::NothingOfModel { .. }, Some(_))
            ),
            "{error}"
        );
    }

    #[test]
    fn an_account_merge_moves_its_history_and_adds_up_its_spend() {
        let (_temp, dir) = state_dir();
        record(&dir, ANTHROPIC, OLD_ACCOUNT, MODEL);
        record(&dir, ANTHROPIC, ACCOUNT, MODEL);
        record(&dir, OPENAI, OLD_ACCOUNT, MODEL);
        let merge = merge(
            &format!("{ANTHROPIC}:{OLD_ACCOUNT}"),
            &format!("{ANTHROPIC}:{ACCOUNT}"),
            None,
        );
        let planned = merge.plan(&dir).unwrap();

        let merged = merge.run(&dir).unwrap();

        assert_eq!(
            ledger(&dir),
            [
                (ANTHROPIC.into(), ACCOUNT.into(), MODEL.into(), input(2)),
                (OPENAI.into(), OLD_ACCOUNT.into(), MODEL.into(), input(1)),
            ],
            "{MERGED}"
        );
        for table in ["cache_warm_episodes", "provider_account_health"] {
            assert_eq!(
                count(
                    &dir,
                    &format!(
                        "SELECT count(*) FROM {table} WHERE provider = 'anthropic' \
                         AND provider_account = '{OLD_ACCOUNT}'"
                    ),
                ),
                0,
                "{MOVED}: {table}"
            );
        }
        assert_eq!(
            count(
                &dir,
                &format!(
                    "SELECT count(*) FROM provider_account_switches WHERE provider = 'anthropic' \
                     AND to_provider_account = '{ACCOUNT}' AND from_provider_account = '{ACCOUNT}'"
                ),
            ),
            2,
            "{MOVED}"
        );
        assert_eq!(
            count(&dir, "SELECT count(*) FROM provider_account_health"),
            2,
            "{KEPT}"
        );
        assert_eq!(merged.tables, planned.tables);
        assert_eq!(
            merged
                .tables
                .iter()
                .map(|table| (table.table.as_str(), table.rows))
                .collect::<Vec<_>>(),
            [
                ("usage_ledger", 1),
                ("cache_warm_episodes", 1),
                ("provider_account_switches", 1),
                ("provider_account_health", 1),
            ]
        );
        assert_eq!(merged.tables[0].tokens, INPUT);
        assert_eq!(merged.tables[0].cost, COST);
        assert_eq!(merged.tables[0].turns, 1);
        assert!(merged.backup.unwrap().is_file());
    }

    #[test]
    fn a_model_filter_moves_only_the_spend_on_matching_models() {
        let (_temp, dir) = state_dir();
        record(&dir, OLD_ENDPOINT, "", MODEL);
        record(&dir, OLD_ENDPOINT, "", OTHER_MODEL);

        merge(OLD_ENDPOINT, ENDPOINT, Some("decision-*"))
            .run(&dir)
            .unwrap();

        assert_eq!(
            ledger(&dir),
            [
                (
                    OLD_ENDPOINT.into(),
                    String::new(),
                    OTHER_MODEL.into(),
                    input(1)
                ),
                (ENDPOINT.into(), String::new(), MODEL.into(), input(1)),
            ],
            "{KEPT}"
        );
        let session_models = |key: &str| {
            count(
                &dir,
                &format!("SELECT count(*) FROM model_usage WHERE model = '{key}'"),
            )
        };
        assert_eq!(session_models(&format!("{ENDPOINT}/{MODEL}")), 1, "{MOVED}");
        assert_eq!(
            session_models(&format!("{OLD_ENDPOINT}/{OTHER_MODEL}")),
            1,
            "{KEPT}"
        );
    }

    #[test]
    fn a_provider_merge_moves_each_sessions_models() {
        let (_temp, dir) = state_dir();
        record(&dir, OLD_PROVIDER, "", MODEL);
        record(&dir, PROVIDER, "", MODEL);

        merge(OLD_PROVIDER, PROVIDER, None).run(&dir).unwrap();

        assert_eq!(
            count(
                &dir,
                &format!(
                    "SELECT sum(input_tokens) FROM model_usage WHERE model = '{PROVIDER}/{MODEL}'"
                ),
            ),
            input(2),
            "{MOVED}"
        );
        assert_eq!(
            ledger(&dir),
            [(PROVIDER.into(), String::new(), MODEL.into(), input(2))],
            "{MERGED}"
        );
    }

    #[test_case(&format!("{ANTHROPIC}:{OLD_ACCOUNT}"), &format!("{ANTHROPIC}:{ACCOUNT}"), None ; "an_account")]
    #[test_case(OLD_PROVIDER, PROVIDER, None ; "a_provider")]
    #[test_case(OLD_ENDPOINT, ENDPOINT, Some(MODEL) ; "some_models_of_an_endpoint")]
    fn an_undo_puts_back_every_row_the_merge_changed(from: &str, into: &str, model: Option<&str>) {
        let (_temp, dir) = state_dir();
        record(&dir, ANTHROPIC, OLD_ACCOUNT, MODEL);
        record(&dir, ANTHROPIC, ACCOUNT, MODEL);
        record(&dir, OLD_PROVIDER, "", MODEL);
        record(&dir, PROVIDER, "", MODEL);
        record(&dir, OLD_ENDPOINT, "", MODEL);
        record(&dir, OLD_ENDPOINT, "", OTHER_MODEL);
        record(&dir, ENDPOINT, "", MODEL);
        let before = dump(&dir);
        let merged = merge(from, into, model).run(&dir).unwrap();
        assert_ne!(dump(&dir), before, "{MOVED}");

        let undone = undo_usage_merge(&dir, &merged.backup.unwrap()).unwrap();

        assert_eq!(dump(&dir), before, "{RESTORED}");
        assert_eq!((undone.from.as_str(), undone.into.as_str()), (into, from));
    }

    #[test]
    fn a_dry_run_changes_nothing() {
        let (_temp, dir) = state_dir();
        record(&dir, OLD_PROVIDER, "", MODEL);
        let before = dump(&dir);

        let planned = merge(OLD_PROVIDER, PROVIDER, None).plan(&dir).unwrap();

        assert_eq!(dump(&dir), before);
        assert_eq!(planned.backup, None);
        assert_eq!(planned.rows(), 2);
    }

    #[test]
    fn the_recorded_models_are_those_of_the_name_alone() {
        let (_temp, dir) = state_dir();
        record(&dir, ANTHROPIC, OLD_ACCOUNT, OTHER_MODEL);
        record(&dir, ANTHROPIC, OLD_ACCOUNT, MODEL);
        record(&dir, ANTHROPIC, ACCOUNT, ACCOUNT_MODEL);

        let database = SessionDatabase::open_read_only(&dir).unwrap();
        let models =
            recorded_models(&database, &subject(&format!("{ANTHROPIC}:{OLD_ACCOUNT}"))).unwrap();

        assert_eq!(models, [MODEL, OTHER_MODEL]);
    }
}
