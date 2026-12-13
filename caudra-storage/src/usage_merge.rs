//! Moves the usage recorded under one name into another's: a provider's, a
//! provider account's, or a named model endpoint's. It fixes history a
//! rename left under the old name, as renames did before they moved usage.
//! A merge first copies every row it changes, as it was, to a backup under
//! `backups/usage-merge/`, from which [`undo_usage_merge`] puts them back
//! while nothing has changed those rows since.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::Timestamp;
use rusqlite::types::Value;
use rusqlite::{Connection, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::backups::{
    UNDONE_ALREADY, back_up_usage_merge, read_usage_merge_backup, retire_usage_merge_backup,
    retired_usage_merge_backup, settle_usage_merge_backup, usage_merge_backup_name,
    usage_merge_backups,
};
use crate::endpoint_usage::{
    ENDPOINT_SEPARATOR, EndpointOwner, UsageClass, endpoints_counted_under, merge_model_usage,
};
use crate::provider_accounts::{merge_usage, validate_provider_slug};
use crate::provider_rename::{ProviderRenames, RENAMED, delete_state, read_state, write_state};
use crate::sessions::{SessionDatabase, SessionError, StoredTokenUsage};
use crate::state::StateKey;
use crate::{StateClass, StateDir, StorageError, now_epoch};

const MERGE_OPERATION: &str = "usage_merge";
const UNDO_OPERATION: &str = "usage_merge_undo";
const BACKUP_VERSION: u32 = 2;
/// Between the provider or endpoint and the model in a session's per-model
/// usage, as in `anthropic/claude`.
const MODEL_SEPARATOR: char = '/';
const PROVIDER_KIND: &str = "provider";
const ACCOUNT_KIND: &str = "provider account";
const PROVIDER_COLUMN: &str = "provider";
const ACCOUNT_COLUMN: &str = "provider_account";
const FROM_ACCOUNT_COLUMN: &str = "from_provider_account";
const TO_ACCOUNT_COLUMN: &str = "to_provider_account";
const MODEL_COLUMN: &str = "model";
const SESSION_COLUMN: &str = "session_id";
/// Holds the keys of the rows a merge touched while an undo reads them.
const KEYS_TABLE: &str = "usage_merge_keys";
const MILLIS_PER_SECOND: u64 = 1000;
/// Each merge and endpoint rename that moved sessions' per-model spend,
/// oldest first, which a session that was running then saves its spend
/// through.
pub(crate) const MOVED_MODELS: StateKey = StateKey {
    name: "usage.moved_models",
    class: StateClass::Persistent,
};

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
        let (provider, account) = match self {
            Self::Provider(provider) => (provider.clone(), None),
            Self::ProviderAccount { provider, name } => (provider.clone(), Some(name.clone())),
            Self::Endpoint { class, name } => (class.usage_provider(name), None),
        };
        Side {
            provider,
            account,
            linked: Vec::new(),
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

    /// Whether a session's per-model usage files spend under this name.
    fn keys_session_models(&self) -> bool {
        !matches!(self, Self::ProviderAccount { .. })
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
    #[error(
        "usage recorded since the merge of {from} into {into} changed the rows it moved, in {tables}. An undo puts back those rows as they were before the merge and loses that usage. To undo it anyway, pass --force"
    )]
    Changed {
        from: String,
        into: String,
        tables: String,
    },
    #[error(
        "the merge committed, but its backup {path} could not be readied for undo: {error}. To undo the merge, rename the backup without its .pending ending"
    )]
    Unsettled { path: PathBuf, error: StorageError },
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
    /// For an account merge, the endpoints whose spend counts under the
    /// account's provider, whose spend on the account moves too.
    linked: Vec<String>,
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
            linked: Vec::new(),
        })
    }

    /// For an account merge, also moves the account's spend on each endpoint
    /// the ledger files spend under, such as `images:chatgpt`, whose spend
    /// `owner` counts under the account's provider. Any other merge reads
    /// nothing.
    pub fn with_endpoints_counted_under(
        self,
        dir: &StateDir,
        owner: EndpointOwner,
    ) -> Result<Self, UsageMergeError> {
        let UsageSubject::ProviderAccount { provider, .. } = &self.from else {
            return Ok(self);
        };
        let endpoints =
            match SessionDatabase::open_read_only(&dir.for_class(StateClass::Persistent)) {
                Ok(database) => endpoints_counted_under(database.connection(), provider, owner)?,
                Err(SessionError::Storage(StorageError::NotFound(_))) => Vec::new(),
                Err(error) => return Err(error.into()),
            };
        Ok(self.with_linked_endpoints(endpoints))
    }

    fn with_linked_endpoints(mut self, endpoints: impl IntoIterator<Item = String>) -> Self {
        if matches!(self.from, UsageSubject::ProviderAccount { .. }) {
            self.linked = endpoints
                .into_iter()
                .filter(|endpoint| UsageClass::of(endpoint).is_some())
                .collect();
        }
        self
    }

    /// What the merge would move, changing nothing and taking no write lock.
    pub fn plan(&self, dir: &StateDir) -> Result<UsageMerged, UsageMergeError> {
        let database = match SessionDatabase::open_read_only(&dir.for_class(StateClass::Persistent))
        {
            Ok(database) => database,
            Err(SessionError::Storage(StorageError::NotFound(_))) => return Err(self.nothing()),
            Err(error) => return Err(error.into()),
        };
        let snapshot = database
            .connection()
            .unchecked_transaction()
            .map_err(SessionError::from)?;
        let planned = self.planned(&snapshot)??;
        Ok(self.merged(&planned, None))
    }

    /// Moves the usage and copies every row it changes to a backup, in one
    /// transaction that gives up only while another writer holds the
    /// database too long. The backup is named for undo once the transaction
    /// commits, so a merge that rolled back leaves none to undo.
    pub fn run(&self, dir: &StateDir) -> Result<UsageMerged, UsageMergeError> {
        let database = SessionDatabase::open_state(&dir.for_class(StateClass::Persistent))?;
        let mut written = Vec::new();
        let committed = database
            .maintenance_transaction(MERGE_OPERATION, |transaction| {
                let planned = match self.planned(transaction)? {
                    Ok(planned) => planned,
                    Err(error) => return Ok(Err(error)),
                };
                self.apply(transaction, &planned)?;
                let backup = self.backup(transaction, &planned)?;
                if self.from.keys_session_models() {
                    record_moved_models(transaction, self.moved_models())?;
                }
                let contents = serde_json::to_vec(&backup).map_err(StorageError::from)?;
                let pending = back_up_usage_merge(dir, &contents, Timestamp::now())?;
                written.push(pending.clone());
                Ok(Ok((self.merged(&planned, None), pending)))
            })
            .map_err(UsageMergeError::from)
            .and_then(|committed| committed);
        let kept = committed.as_ref().ok().map(|(_, pending)| pending);
        for path in written.iter().filter(|path| Some(*path) != kept) {
            let _ = fs::remove_file(path);
        }
        let (mut merged, pending) = committed?;
        merged.backup = Some(settle_usage_merge_backup(&pending).map_err(|error| {
            UsageMergeError::Unsettled {
                path: pending,
                error,
            }
        })?);
        tracing::info!(
            from = %merged.from,
            into = %merged.into,
            model = merged.model.as_deref(),
            linked = ?self.linked,
            rows = merged.rows(),
            backup = ?merged.backup,
            "merged recorded usage"
        );
        Ok(merged)
    }

    fn nothing(&self) -> UsageMergeError {
        let from = self.from.to_string();
        match &self.model {
            Some(model) => UsageMergeError::NothingOfModel {
                from,
                model: model.clone(),
            },
            None => UsageMergeError::Nothing(from),
        }
    }

    fn sides(&self) -> (Side, Side) {
        let side = |subject: &UsageSubject| Side {
            linked: self.linked.clone(),
            ..subject.side()
        };
        (side(&self.from), side(&self.into))
    }

    fn moved_models(&self) -> MovedModels {
        MovedModels {
            from: self.from.side().provider,
            into: self.into.side().provider,
            model: self.model.clone(),
            at: now_epoch(),
        }
    }

    fn planned(
        &self,
        connection: &Connection,
    ) -> Result<Result<Vec<Planned>, UsageMergeError>, SessionError> {
        let (from, into) = self.sides();
        let model = self.model.as_deref();
        let mut planned = Vec::new();
        for &(table, binding) in self.from.tables() {
            if model.is_some() && !table.model {
                continue;
            }
            let (selection, values) = selection(binding, &from, model);
            let rows = read(
                connection,
                &format!("SELECT * FROM {} WHERE {selection}", table.name),
                values,
            )?;
            if rows.rows.is_empty() {
                continue;
            }
            let landed = match table.fold {
                Fold::Sum(_) => landed(connection, table, binding, &rows, &from, &into, model)?,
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
            return Ok(Err(self.nothing()));
        }
        Ok(Ok(planned))
    }

    fn apply(
        &self,
        transaction: &Transaction<'_>,
        planned: &[Planned],
    ) -> Result<(), SessionError> {
        let (from, into) = self.sides();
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

    /// The rows `planned` changes as they were, with a fingerprint of the
    /// rows the merge left at their keys, read after it applied.
    fn backup(&self, connection: &Connection, planned: &[Planned]) -> Result<Backup, SessionError> {
        let tables = planned
            .iter()
            .map(|step| {
                let landed = step.landed.iter().map(|(key, _)| key.clone());
                Ok(BackedUp {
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
                    after: fingerprint(
                        connection,
                        step.table,
                        touched(step.table, &step.rows, landed),
                    )?,
                })
            })
            .collect::<Result<_, SessionError>>()?;
        Ok(Backup {
            version: BACKUP_VERSION,
            from: self.from.to_string(),
            into: self.into.to_string(),
            model: self.model.clone(),
            tables,
        })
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

/// Puts back every row the merge whose backup is `backup` changed, as the
/// backup holds it, and marks the backup undone. `backup` names a file in
/// the usage merge backups directory, by name or by path. Refuses when usage
/// recorded since changed the rows the merge moved, since the undo would
/// lose it, unless `force`.
pub fn undo_usage_merge(
    dir: &StateDir,
    backup: &Path,
    force: bool,
) -> Result<UsageMerged, UsageMergeError> {
    let path = backup_path(dir, backup)?;
    let unreadable = |reason: String| UsageMergeError::Backup {
        path: path.clone(),
        reason,
    };
    let backup: Backup = serde_json::from_slice(&read_usage_merge_backup(&path)?)
        .map_err(|error| unreadable(error.to_string()))?;
    if backup.version != BACKUP_VERSION {
        return Err(unreadable(format!(
            "it has version {}, and this Caudra restores version {BACKUP_VERSION}",
            backup.version
        )));
    }
    let database = SessionDatabase::open_state(&dir.for_class(StateClass::Persistent))?;
    let (restored, changed) =
        database.maintenance_transaction(UNDO_OPERATION, |transaction| {
            let tables = match validated(transaction, &backup)? {
                Ok(tables) => tables,
                Err(reason) => return Ok(Err(unreadable(reason))),
            };
            let mut changed = Vec::new();
            for (table, backed_up, rows) in &tables {
                let landed = backed_up.landed.iter().map(|landing| values(&landing.key));
                if fingerprint(transaction, table, touched(table, rows, landed))? != backed_up.after
                {
                    changed.push(table.name);
                }
            }
            if !changed.is_empty() && !force {
                return Ok(Err(UsageMergeError::Changed {
                    from: backup.from.clone(),
                    into: backup.into.clone(),
                    tables: changed.join(", "),
                }));
            }
            for (table, backed_up, rows) in &tables {
                restore(transaction, table, backed_up, rows)?;
            }
            forget_moved_models(transaction, &backup)?;
            let restored = tables
                .iter()
                .map(|(table, _, rows)| moved(table, rows))
                .collect::<Vec<_>>();
            Ok(Ok((restored, changed)))
        })??;
    if let Err(error) = retire_usage_merge_backup(&path) {
        tracing::warn!(backup = %path.display(), %error, "could not mark an undone usage merge backup undone");
    }
    tracing::info!(
        from = %backup.into,
        into = %backup.from,
        backup = %path.display(),
        changed_since = ?changed,
        "undid a usage merge"
    );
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
            "SELECT DISTINCT {MODEL_COLUMN} FROM {} WHERE {selection} ORDER BY {MODEL_COLUMN}",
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

/// One merge or endpoint rename that moved sessions' spend on `from`'s
/// models, or on those `model` matches, to `into`'s, at `at` in seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct MovedModels {
    pub(crate) from: String,
    pub(crate) into: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    pub(crate) at: u64,
}

pub(crate) fn record_moved_models(
    transaction: &Transaction<'_>,
    moved: MovedModels,
) -> Result<(), SessionError> {
    let mut log: Vec<MovedModels> = read_state(transaction, MOVED_MODELS)?.unwrap_or_default();
    log.push(moved);
    write_state(transaction, MOVED_MODELS, &log)
}

fn forget_moved_models(transaction: &Transaction<'_>, backup: &Backup) -> Result<(), SessionError> {
    let mut log: Vec<MovedModels> = read_state(transaction, MOVED_MODELS)?.unwrap_or_default();
    let Some(index) = log.iter().rposition(|moved| {
        moved.from == backup.from && moved.into == backup.into && moved.model == backup.model
    }) else {
        return Ok(());
    };
    log.remove(index);
    if log.is_empty() {
        return delete_state(transaction, MOVED_MODELS);
    }
    write_state(transaction, MOVED_MODELS, &log)
}

/// A session's per-model spend `usage`, with each key that a provider
/// rename, an endpoint rename or a usage merge moved after the session was
/// created at `created_at`, in seconds, under the name it moved to. A
/// session still running when its spend moved then saves it where it went,
/// rather than putting it back under the old name.
pub(crate) fn current_model_usage<'a>(
    transaction: &Transaction<'_>,
    created_at: u64,
    usage: &'a HashMap<String, StoredTokenUsage>,
) -> Result<Cow<'a, HashMap<String, StoredTokenUsage>>, SessionError> {
    let renames: ProviderRenames = read_state(transaction, RENAMED)?.unwrap_or_default();
    let mut moves: Vec<MovedModels> = read_state(transaction, MOVED_MODELS)?.unwrap_or_default();
    moves.extend(renames.into_iter().map(|(from, renamed)| MovedModels {
        from,
        into: renamed.to,
        model: None,
        at: renamed.at_ms / MILLIS_PER_SECOND,
    }));
    moves.retain(|moved| moved.at >= created_at);
    if moves.is_empty() {
        return Ok(Cow::Borrowed(usage));
    }
    moves.sort_by_key(|moved| moved.at);
    let mut current = HashMap::with_capacity(usage.len());
    let mut changed = false;
    for (key, spend) in usage {
        let moved = current_key(transaction, key, &moves)?;
        changed |= moved.is_some();
        *current
            .entry(moved.unwrap_or_else(|| key.clone()))
            .or_default() += *spend;
    }
    Ok(if changed {
        Cow::Owned(current)
    } else {
        Cow::Borrowed(usage)
    })
}

/// Where the latest of `moves` took the per-model key `key`, `None` when
/// none moved it.
fn current_key(
    connection: &Connection,
    key: &str,
    moves: &[MovedModels],
) -> Result<Option<String>, SessionError> {
    let Some((provider, model)) = key.split_once(MODEL_SEPARATOR) else {
        return Ok(None);
    };
    let mut current = provider.to_owned();
    let mut seen = BTreeSet::new();
    while seen.insert(current.clone()) {
        let mut next = None;
        for moved in moves.iter().rev().filter(|moved| moved.from == current) {
            let matches = match &moved.model {
                Some(glob) => {
                    connection
                        .query_row("SELECT ?1 GLOB ?2", params![model, glob], |row| row.get(0))?
                }
                None => true,
            };
            if matches {
                next = Some(moved.into.clone());
                break;
            }
        }
        match next {
            Some(next) => current = next,
            None => break,
        }
    }
    Ok((current != provider).then(|| format!("{current}{MODEL_SEPARATOR}{model}")))
}

/// The backup `given` names, by name or by a path into the usage merge
/// backups directory, refusing any other file.
fn backup_path(dir: &StateDir, given: &Path) -> Result<PathBuf, UsageMergeError> {
    let backups = usage_merge_backups(dir)?;
    let refused = |reason: String| UsageMergeError::Backup {
        path: given.to_owned(),
        reason,
    };
    let Some(name) = given.file_name().and_then(|name| name.to_str()) else {
        return Err(refused("it names no backup".to_owned()));
    };
    if let Some(parent) = given
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        && fs::canonicalize(parent).ok() != fs::canonicalize(&backups).ok()
    {
        return Err(refused(format!(
            "only a backup in {} can be undone",
            backups.display()
        )));
    }
    usage_merge_backup_name(name).map_err(|reason| refused(reason.to_owned()))?;
    let path = backups.join(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(path),
        Ok(_) => Err(refused("it is not a regular file".to_owned())),
        Err(_) if retired_usage_merge_backup(&path).is_file() => {
            Err(refused(UNDONE_ALREADY.to_owned()))
        }
        Err(error) => Err(refused(error.to_string())),
    }
}

/// A table of the backup, the backup's rows of it, and those rows as values.
type Restoring<'a> = (&'static Table, &'a BackedUp, Rows);

/// Each table of `backup` with its rows, once every table, column and row
/// matches the database, `Err` with what does not.
fn validated<'a>(
    connection: &Connection,
    backup: &'a Backup,
) -> Result<Result<Vec<Restoring<'a>>, String>, SessionError> {
    let mut tables = Vec::new();
    for backed_up in &backup.tables {
        let Some(table) = ALL_TABLES
            .into_iter()
            .find(|table| table.name == backed_up.table)
        else {
            return Ok(Err(format!(
                "it names the table {}, which no merge changes",
                backed_up.table
            )));
        };
        if columns(connection, table.name)? != backed_up.columns {
            return Ok(Err(format!("the columns of {} changed since", table.name)));
        }
        let width = backed_up.columns.len();
        let fits = backed_up.rows.iter().all(|row| row.len() == width)
            && backed_up.landed.iter().all(|landing| {
                landing.key.len() == table.key.len()
                    && landing
                        .before
                        .as_ref()
                        .is_none_or(|before| before.len() == width)
            });
        if !fits {
            return Ok(Err(format!(
                "its rows of {} do not fit the table",
                table.name
            )));
        }
        let rows = Rows {
            columns: backed_up.columns.clone(),
            rows: backed_up.rows.iter().map(|row| values(row)).collect(),
        };
        tables.push((table, backed_up, rows));
    }
    Ok(Ok(tables))
}

/// Puts `backed_up`'s rows back: each row the moved spend landed on as it
/// was before, and each moved row in place of whatever holds its key now.
/// An upsert rather than `INSERT OR REPLACE`, which would delete a task and
/// with it, through cascading foreign keys, its turns and their models.
fn restore(
    transaction: &Transaction<'_>,
    table: &Table,
    backed_up: &BackedUp,
    rows: &Rows,
) -> Result<(), SessionError> {
    let delete = format!("DELETE FROM {} WHERE {}", table.name, key_selection(table));
    let insert = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        table.name,
        rows.columns.join(", "),
        vec!["?"; rows.columns.len()].join(", ")
    );
    let updates: Vec<String> = rows
        .columns
        .iter()
        .filter(|column| !table.key.contains(&column.as_str()))
        .map(|column| format!("{column} = excluded.{column}"))
        .collect();
    let upsert = format!(
        "{insert} ON CONFLICT ({}) DO {}",
        table.key.join(", "),
        if updates.is_empty() {
            "NOTHING".to_owned()
        } else {
            format!("UPDATE SET {}", updates.join(", "))
        }
    );
    for landing in &backed_up.landed {
        transaction
            .prepare_cached(&delete)?
            .execute(params_from_iter(values(&landing.key)))?;
        if let Some(before) = &landing.before {
            let before = values(before);
            if !parent_gone(transaction, table, rows, &before)? {
                transaction
                    .prepare_cached(&insert)?
                    .execute(params_from_iter(before))?;
            }
        }
    }
    for row in &rows.rows {
        if !parent_gone(transaction, table, rows, row)? {
            transaction
                .prepare_cached(&upsert)?
                .execute(params_from_iter(row.iter()))?;
        }
    }
    Ok(())
}

/// Whether the row a restored row belongs to, such as its session, is gone,
/// so the restored row would have nothing to belong to.
fn parent_gone(
    connection: &Connection,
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
    let exists: bool = connection
        .prepare_cached(&format!(
            "SELECT EXISTS(SELECT 1 FROM {} WHERE {} = ?1)",
            parent.table, parent.key
        ))?
        .query_row([value], |row| row.get(0))?;
    Ok(!exists)
}

/// The keys of `rows` and the keys `landed`, every key a merge of them
/// touches.
fn touched(
    table: &Table,
    rows: &Rows,
    landed: impl Iterator<Item = Vec<Value>>,
) -> Vec<Vec<Value>> {
    rows.rows
        .iter()
        .map(|row| key(table, rows, row))
        .chain(landed)
        .collect()
}

/// A digest of the rows at `keys` now, by which an undo tells whether
/// anything changed them since the merge.
fn fingerprint(
    connection: &Connection,
    table: &Table,
    keys: Vec<Vec<Value>>,
) -> Result<String, SessionError> {
    let key = table.key.join(", ");
    connection.execute_batch(&format!(
        "DROP TABLE IF EXISTS temp.{KEYS_TABLE}; \
         CREATE TEMP TABLE {KEYS_TABLE} ({key}, PRIMARY KEY ({key})) WITHOUT ROWID;"
    ))?;
    {
        let mut insert = connection.prepare(&format!(
            "INSERT OR IGNORE INTO temp.{KEYS_TABLE} VALUES ({})",
            vec!["?"; table.key.len()].join(", ")
        ))?;
        for key in keys {
            insert.execute(params_from_iter(key))?;
        }
    }
    let order = table
        .key
        .iter()
        .map(|column| format!("target.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    let rows = read(
        connection,
        &format!(
            "SELECT target.* FROM temp.{KEYS_TABLE} AS landing JOIN main.{} AS target ON {} \
             ORDER BY {order}",
            table.name,
            joined(table, "target", "landing")
        ),
        Vec::new(),
    )?;
    connection.execute_batch(&format!("DROP TABLE temp.{KEYS_TABLE}"))?;
    let mut digest = Sha256::new();
    for row in &rows.rows {
        digest.update(format!("{row:?}\n"));
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// The provider and account a name's rows carry, as the usage ledger files
/// them.
struct Side {
    provider: String,
    account: Option<String>,
    /// Endpoint keys whose rows carry the account too, for an account's
    /// side.
    linked: Vec<String>,
}

impl Side {
    fn account(&self) -> &str {
        self.account.as_deref().unwrap_or_default()
    }

    /// What a session's per-model usage starts each model's key with.
    fn prefix(&self) -> String {
        format!("{}{MODEL_SEPARATOR}", self.provider)
    }

    /// The `provider IN (…)` test for the account's provider and its linked
    /// endpoints, with its values.
    fn providers(&self) -> (String, Vec<Value>) {
        let values: Vec<Value> = [&self.provider]
            .into_iter()
            .chain(&self.linked)
            .map(|provider| text(provider))
            .collect();
        (
            format!(
                "{PROVIDER_COLUMN} IN ({})",
                vec!["?"; values.len()].join(", ")
            ),
            values,
        )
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
    column: SESSION_COLUMN,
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
        PROVIDER_COLUMN,
        ACCOUNT_COLUMN,
        MODEL_COLUMN,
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
    key: &[SESSION_COLUMN, MODEL_COLUMN],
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
        PROVIDER_COLUMN,
        MODEL_COLUMN,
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
    key: &[SESSION_COLUMN, "prompt_id"],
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
    key: &[SESSION_COLUMN, "seq"],
    fold: Fold::Relabel,
    model: false,
    tokens: &[],
    cost: None,
    turns: &[],
    parent: Some(SESSION_PARENT),
};
static HEALTH: Table = Table {
    name: "provider_account_health",
    key: &[PROVIDER_COLUMN, ACCOUNT_COLUMN],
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
    let accounts = from.account.as_deref().zip(into.account.as_deref());
    let mut moved = merge_usage(
        transaction,
        (&from.provider, &into.provider),
        accounts,
        model,
    )?;
    if accounts.is_some() {
        for linked in &from.linked {
            moved += merge_usage(transaction, (linked, linked), accounts, model)?;
        }
    }
    Ok(moved)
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

fn text(text: &str) -> Value {
    Value::Text(text.to_owned())
}

/// The `WHERE` clause that picks `from`'s rows, of the models `model`
/// matches when given, with its values.
fn selection(binding: Binding, from: &Side, model: Option<&str>) -> (String, Vec<Value>) {
    let (mut clause, mut values) = match binding {
        Binding::Provider => (format!("{PROVIDER_COLUMN} = ?"), vec![text(&from.provider)]),
        Binding::Account => {
            let (providers, mut values) = from.providers();
            values.push(text(from.account()));
            (format!("{providers} AND {ACCOUNT_COLUMN} = ?"), values)
        }
        Binding::Switch => {
            let (providers, mut values) = from.providers();
            values.extend([text(from.account()), text(from.account())]);
            (
                format!("{providers} AND ({FROM_ACCOUNT_COLUMN} = ? OR {TO_ACCOUNT_COLUMN} = ?)"),
                values,
            )
        }
        Binding::ModelPrefix => (
            format!("substr({MODEL_COLUMN}, 1, length(?)) = ?"),
            vec![text(&from.prefix()), text(&from.prefix())],
        ),
    };
    if let Some(model) = model {
        match binding {
            Binding::ModelPrefix => {
                clause.push_str(&format!(
                    " AND substr({MODEL_COLUMN}, length(?) + 1) GLOB ?"
                ));
                values.push(text(&from.prefix()));
            }
            Binding::Provider | Binding::Account | Binding::Switch => {
                clause.push_str(&format!(" AND {MODEL_COLUMN} GLOB ?"));
            }
        }
        values.push(text(model));
    }
    (clause, values)
}

/// The `SET` clause that gives `from`'s rows `into`'s name, with its values.
fn relabel(binding: Binding, from: &Side, into: &Side) -> (String, Vec<Value>) {
    match binding {
        Binding::Provider => (format!("{PROVIDER_COLUMN} = ?"), vec![text(&into.provider)]),
        Binding::Account => (format!("{ACCOUNT_COLUMN} = ?"), vec![text(into.account())]),
        Binding::Switch => (
            format!(
                "{FROM_ACCOUNT_COLUMN} = CASE {FROM_ACCOUNT_COLUMN} WHEN ? THEN ? \
                     ELSE {FROM_ACCOUNT_COLUMN} END, \
                 {TO_ACCOUNT_COLUMN} = CASE {TO_ACCOUNT_COLUMN} WHEN ? THEN ? \
                     ELSE {TO_ACCOUNT_COLUMN} END"
            ),
            vec![
                text(from.account()),
                text(into.account()),
                text(from.account()),
                text(into.account()),
            ],
        ),
        Binding::ModelPrefix => (
            format!("{MODEL_COLUMN} = ? || substr({MODEL_COLUMN}, length(?) + 1)"),
            vec![text(&into.prefix()), text(&from.prefix())],
        ),
    }
}

/// The SQL that gives `column` of a row of a summed table under `from` its
/// value under `into`, with its values.
fn renamed_column(
    binding: Binding,
    column: &str,
    from: &Side,
    into: &Side,
) -> (String, Vec<Value>) {
    match (binding, column) {
        (Binding::Provider, PROVIDER_COLUMN) => ("?".to_owned(), vec![text(&into.provider)]),
        (Binding::Account, ACCOUNT_COLUMN) => ("?".to_owned(), vec![text(into.account())]),
        (Binding::ModelPrefix, MODEL_COLUMN) => (
            format!("? || substr({MODEL_COLUMN}, length(?) + 1)"),
            vec![text(&into.prefix()), text(&from.prefix())],
        ),
        _ => (column.to_owned(), Vec::new()),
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
        Binding::Provider => set(PROVIDER_COLUMN, into.provider.clone()),
        Binding::Account => set(ACCOUNT_COLUMN, into.account().to_owned()),
        Binding::Switch => {
            for column in [FROM_ACCOUNT_COLUMN, TO_ACCOUNT_COLUMN] {
                if rows.cell(row, column) == Some(&text(from.account())) {
                    set(column, into.account().to_owned());
                }
            }
        }
        Binding::ModelPrefix => {
            if let Some(Value::Text(model)) = rows.cell(row, MODEL_COLUMN)
                && let Some(rest) = model.strip_prefix(&from.prefix())
            {
                set(MODEL_COLUMN, format!("{}{rest}", into.prefix()));
            }
        }
    }
    renamed
}

/// The key of every row the moved `rows` land on, with that row as it was
/// before the merge, `None` where there was none, read in one query.
fn landed(
    connection: &Connection,
    table: &Table,
    binding: Binding,
    rows: &Rows,
    from: &Side,
    into: &Side,
    model: Option<&str>,
) -> Result<Vec<Landed>, SessionError> {
    let mut values = Vec::new();
    let landing = table
        .key
        .iter()
        .map(|column| {
            let (expression, mut renamed) = renamed_column(binding, column, from, into);
            values.append(&mut renamed);
            format!("{expression} AS {column}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let (selection, mut selected) = selection(binding, from, model);
    values.append(&mut selected);
    let found = read(
        connection,
        &format!(
            "SELECT target.* FROM (SELECT DISTINCT {landing} FROM {name} WHERE {selection}) \
             AS landing JOIN {name} AS target ON {joined}",
            name = table.name,
            joined = joined(table, "target", "landing"),
        ),
        values,
    )?;
    let mut before: HashMap<String, Vec<Value>> = found
        .rows
        .iter()
        .map(|row| (format!("{:?}", key(table, &found, row)), row.clone()))
        .collect();
    let mut landed = BTreeMap::new();
    for row in &rows.rows {
        let key = key(table, rows, &renamed(binding, rows, row, from, into));
        landed
            .entry(format!("{key:?}"))
            .or_insert_with_key(|sorted| (key, before.remove(sorted)));
    }
    Ok(landed.into_values().collect())
}

/// `left` and `right` rows of `table` that share a key.
fn joined(table: &Table, left: &str, right: &str) -> String {
    table
        .key
        .iter()
        .map(|column| format!("{left}.{column} = {right}.{column}"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn key(table: &Table, rows: &Rows, row: &[Value]) -> Vec<Value> {
    table
        .key
        .iter()
        .filter_map(|column| rows.cell(row, column).cloned())
        .collect()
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

fn columns(connection: &Connection, table: &str) -> Result<Vec<String>, SessionError> {
    Ok(connection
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
    /// The fingerprint of the rows at every key the merge touched, as it
    /// left them.
    after: String,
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
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use rusqlite::types::Value;
    use rusqlite::{Connection, params};
    use serde_json::Value as Json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        ACCOUNT_KIND, ALL_TABLES, PROVIDER_KIND, UsageMerge, UsageMergeError, UsageSubject,
        recorded_models, undo_usage_merge,
    };
    use crate::StateDir;
    use crate::backups::UNDONE_ALREADY;
    use crate::cache_warming::{CacheWarmEpisode, CacheWarmLedger, EpisodeKind, EpisodeOutcome};
    use crate::id::SessionId;
    use crate::provider_account_switches::StoredProviderAccountSwitch;
    use crate::provider_accounts::{StoredProviderAccountHealth, save_provider_account_health};
    use crate::sessions::{SESSIONS_DB_FILE, Session, SessionDatabase, StoredTokenUsage};
    use crate::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};

    const ANTHROPIC: &str = "anthropic";
    const OPENAI: &str = "openai";
    const OLD_ACCOUNT: &str = "1-anthropic2-bornbyte-com-s-organization";
    const ACCOUNT: &str = "anthropic2";
    const OLD_PROVIDER: &str = "ninfer-4090";
    const PROVIDER: &str = "ninfer";
    const OLD_ENDPOINT: &str = "decisions:decision";
    const ENDPOINT: &str = "decisions:qwen4-35b-a3b";
    const IMAGE_ENDPOINT: &str = "images:chatgpt";
    const MODEL: &str = "decision-1";
    const MODEL_GLOB: &str = "decision-*";
    const OTHER_MODEL: &str = "gpt-6-luna";
    const ACCOUNT_MODEL: &str = "claude-sonnet";
    const CWD: &str = "/project";
    const MODE: &str = "auto";
    const STOP_REASON: &str = "next_request";
    const SUMMARY: &str = "switched";
    const QUESTION: &str = "outcome";
    const LABEL: &str = "succeeded";
    const OBSERVED_AT: u64 = 1_767_225_600_000;
    const INPUT: u64 = 100;
    const COST: f64 = 0.25;
    const LATER: u64 = 3600;
    const MOVED: &str = "every row under the old name must move to the new one";
    const MERGED: &str = "spend already under the new name must add up with the spend that moves";
    const KEPT: &str = "rows of other names and models must stay where they were";
    const RESTORED: &str = "an undo must leave every row as it was before the merge";
    const UNTOUCHED: &str = "a refused undo must change nothing";
    const RETIRED: &str = "an undone backup must not be applied again";
    const SAVED_WHERE_MOVED: &str =
        "a session running through a merge must save its spend where the merge moved it";
    /// Every table an undo may touch besides the ones a merge changes: the
    /// cascading children of a task, and the state the merge logs its moved
    /// models in.
    const ALSO_TOUCHED: [&str; 3] = ["efficiency_turns", "efficiency_labels", "state"];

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

    fn connection(dir: &StateDir) -> Connection {
        Connection::open(dir.path().join(SESSIONS_DB_FILE)).unwrap()
    }

    fn session(provider: &str, model: &str) -> TestSession {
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
        session
    }

    /// One turn of `model` on `provider`'s `account` in the ledger, in a
    /// session's per-model usage, and in a cache warming episode, with a
    /// quota reading of the account and a switch to it. Answers the session.
    fn record(dir: &StateDir, provider: &str, account: &str, model: &str) -> SessionId {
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
        let session = session(provider, model);
        let mut database = SessionDatabase::open(dir).unwrap();
        database.save(&session, None).unwrap();
        if account.is_empty() {
            return session.id;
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
        session.id
    }

    /// A settled task of `session` on `provider`'s `model`, with a labelled
    /// turn that spent on `provider` and on each of `also`, and the turn's
    /// totals.
    fn record_task(dir: &StateDir, session: SessionId, provider: &str, model: &str, also: &[&str]) {
        let connection = connection(dir);
        let session = session.as_bytes().as_slice();
        connection
            .execute(
                "INSERT INTO efficiency_tasks (session_id, kind, started_at, closed_at, \
                     close_reason, outcome, outcome_source, confirmed, uncertain, turns, \
                     corrections, provider, model, effort, mixed, cwd, steps, tool_calls, \
                     tool_errors, input, cache_read, cache_write, output, reasoning, cost, \
                     unpriced, subscription, subagent_cost, compaction_cost, duration_ms) \
                 VALUES (?1, 'main', 0, 0, 'quiet', 'succeeded', 'signal', 1, 0, 1, 0, ?2, ?3, \
                     '', 0, ?4, 1, 0, 0, ?5, 0, 0, 0, 0, ?6, 0, 0, 0, 0, 0)",
                params![session, provider, model, CWD, input(1), COST],
            )
            .unwrap();
        let task = connection.last_insert_rowid();
        connection
            .execute(
                "INSERT INTO efficiency_turns (session_id, prompt_id, started_at, ended_at, cwd, \
                     origin, end_reason, tool_calls, tool_errors, settled_at, task) \
                 VALUES (?1, randomblob(16), 0, 0, ?2, 'user', 'finished', 0, 0, 0, ?3)",
                params![session, CWD, task],
            )
            .unwrap();
        let turn = connection.last_insert_rowid();
        for provider in [provider].into_iter().chain(also.iter().copied()) {
            connection
                .execute(
                    "INSERT INTO efficiency_turn_models (turn, purpose, provider, model, effort, \
                         subscription, steps, input, cache_read, cache_write, output, reasoning, \
                         cost, unpriced) \
                     VALUES (?1, 'chat', ?2, ?3, '', 0, 1, ?4, 0, 0, 0, 0, ?5, 0)",
                    params![turn, provider, model, input(1), COST],
                )
                .unwrap();
        }
        connection
            .execute(
                "INSERT INTO efficiency_labels (turn, question, label, probability) \
                 VALUES (?1, ?2, ?3, 1.0)",
                params![turn, QUESTION, LABEL],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO turn_totals (session_id, prompt_id, input_tokens, output_tokens, \
                     cache_creation_input_tokens, cache_read_input_tokens, cost_usd, model, \
                     provider) \
                 VALUES (?1, randomblob(16), ?2, 0, 0, 0, ?3, ?4, ?5)",
                params![session, input(1), COST, model, provider],
            )
            .unwrap();
    }

    /// Every row of every table a merge or an undo can change, as text,
    /// sorted.
    fn dump(dir: &StateDir) -> BTreeMap<&'static str, Vec<String>> {
        let connection = connection(dir);
        ALL_TABLES
            .into_iter()
            .map(|table| table.name)
            .chain(ALSO_TOUCHED)
            .map(|table| {
                let mut statement = connection
                    .prepare(&format!("SELECT * FROM {table}"))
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
                (table, rows)
            })
            .collect()
    }

    /// `(provider, account, model, input)` of each ledger row, sorted.
    fn ledger(dir: &StateDir) -> Vec<(String, String, String, i64)> {
        connection(dir)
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

    /// `(model key, input)` of each session's per-model row, sorted.
    fn session_models(dir: &StateDir) -> Vec<(String, i64)> {
        connection(dir)
            .prepare("SELECT model, sum(input_tokens) FROM model_usage GROUP BY 1 ORDER BY 1")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn count(dir: &StateDir, table: &str, provider: &str, account: &str) -> i64 {
        connection(dir)
            .query_row(
                &format!(
                    "SELECT count(*) FROM {table} WHERE provider = ?1 AND provider_account = ?2"
                ),
                params![provider, account],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn input(rows: usize) -> i64 {
        i64::try_from(INPUT).unwrap() * i64::try_from(rows).unwrap()
    }

    fn row(
        provider: &str,
        account: &str,
        model: &str,
        rows: usize,
    ) -> (String, String, String, i64) {
        (provider.into(), account.into(), model.into(), input(rows))
    }

    fn account(provider: &str, name: &str) -> String {
        format!("{provider}:{name}")
    }

    #[test_case(ANTHROPIC, PROVIDER_KIND ; "a_provider")]
    #[test_case("anthropic:default", ACCOUNT_KIND ; "an_account")]
    #[test_case(OLD_ENDPOINT, "decision model" ; "a_decision_model")]
    #[test_case(IMAGE_ENDPOINT, "image model" ; "an_image_model")]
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
    #[test_case(OLD_ENDPOINT, IMAGE_ENDPOINT ; "endpoints_of_two_classes")]
    fn a_merge_across_kinds_is_refused(from: &str, into: &str) {
        let error = UsageMerge::new(subject(from), subject(into), None).unwrap_err();
        assert!(matches!(error, UsageMergeError::Kinds { .. }), "{error}");
    }

    #[test_case("openai:default" ; "into_another_providers_account")]
    #[test_case("anthropic:default" ; "into_itself")]
    fn an_account_merges_only_into_another_account_of_its_provider(into: &str) {
        let error = UsageMerge::new(subject("anthropic:default"), subject(into), None).unwrap_err();
        assert!(
            matches!(
                error,
                UsageMergeError::Providers { .. } | UsageMergeError::Same(_)
            ),
            "{error}"
        );
    }

    #[test_case(None ; "every_model")]
    #[test_case(Some(OTHER_MODEL) ; "one_model")]
    fn a_merge_of_nothing_is_refused(model: Option<&str>) {
        let (_temp, dir) = state_dir();
        record(&dir, ANTHROPIC, ACCOUNT, MODEL);

        let error = merge(
            &account(ANTHROPIC, OLD_ACCOUNT),
            &account(ANTHROPIC, ACCOUNT),
            model,
        )
        .run(&dir)
        .unwrap_err();

        assert!(
            matches!(
                (&error, model),
                (UsageMergeError::Nothing(_), None)
                    | (UsageMergeError::NothingOfModel { .. }, Some(_))
            ),
            "{error}"
        );
    }

    #[test_case(None, &[("usage_ledger", 1), ("cache_warm_episodes", 1), ("provider_account_switches", 1), ("provider_account_health", 1)] ; "its_own")]
    #[test_case(Some(OPENAI), &[("usage_ledger", 1), ("cache_warm_episodes", 1), ("provider_account_switches", 1), ("provider_account_health", 1)] ; "not_an_endpoint_of_another_provider")]
    #[test_case(Some(ANTHROPIC), &[("usage_ledger", 2), ("cache_warm_episodes", 2), ("provider_account_switches", 2), ("provider_account_health", 2)] ; "with_an_endpoint_counted_under_its_provider")]
    fn an_account_merge_moves_its_history_and_adds_up_its_spend(
        image_owner: Option<&str>,
        tables: &[(&str, u64)],
    ) {
        let (_temp, dir) = state_dir();
        record(&dir, ANTHROPIC, OLD_ACCOUNT, MODEL);
        record(&dir, ANTHROPIC, ACCOUNT, MODEL);
        record(&dir, OPENAI, OLD_ACCOUNT, MODEL);
        record(&dir, IMAGE_ENDPOINT, OLD_ACCOUNT, MODEL);
        let merge = merge(
            &account(ANTHROPIC, OLD_ACCOUNT),
            &account(ANTHROPIC, ACCOUNT),
            None,
        )
        .with_endpoints_counted_under(&dir, &|class, name| {
            (class.usage_provider(name) == IMAGE_ENDPOINT)
                .then_some(image_owner)
                .flatten()
                .map(str::to_owned)
        })
        .unwrap();
        let planned = merge.plan(&dir).unwrap();

        let merged = merge.run(&dir).unwrap();

        let image_account = if image_owner == Some(ANTHROPIC) {
            ACCOUNT
        } else {
            OLD_ACCOUNT
        };
        assert_eq!(
            ledger(&dir),
            [
                row(ANTHROPIC, ACCOUNT, MODEL, 2),
                row(IMAGE_ENDPOINT, image_account, MODEL, 1),
                row(OPENAI, OLD_ACCOUNT, MODEL, 1),
            ],
            "{MERGED}"
        );
        for table in ["cache_warm_episodes", "provider_account_health"] {
            assert_eq!(
                count(&dir, table, ANTHROPIC, OLD_ACCOUNT),
                0,
                "{MOVED}: {table}"
            );
            assert_eq!(
                count(&dir, table, OPENAI, OLD_ACCOUNT),
                1,
                "{KEPT}: {table}"
            );
        }
        assert_eq!(merged.tables, planned.tables);
        assert_eq!(
            merged
                .tables
                .iter()
                .map(|table| (table.table.as_str(), table.rows))
                .collect::<Vec<_>>(),
            tables
        );
        assert_eq!(merged.tables[0].cost, COST * tables[0].1 as f64);
        assert!(merged.backup.unwrap().is_file());
    }

    #[test_case(OLD_PROVIDER, PROVIDER, None, &[(PROVIDER, MODEL, 2)] ; "a_provider")]
    #[test_case(OLD_ENDPOINT, ENDPOINT, Some(MODEL_GLOB), &[(OLD_ENDPOINT, OTHER_MODEL, 1), (ENDPOINT, MODEL, 2)] ; "the_matching_models_of_an_endpoint")]
    fn a_merge_moves_each_sessions_models_with_the_ledger(
        from: &str,
        into: &str,
        model: Option<&str>,
        expected: &[(&str, &str, usize)],
    ) {
        let (_temp, dir) = state_dir();
        record(&dir, from, "", MODEL);
        record(&dir, into, "", MODEL);
        if model.is_some() {
            record(&dir, from, "", OTHER_MODEL);
        }

        merge(from, into, model).run(&dir).unwrap();

        assert_eq!(
            ledger(&dir),
            expected
                .iter()
                .map(|(provider, model, rows)| row(provider, "", model, *rows))
                .collect::<Vec<_>>(),
            "{MERGED}"
        );
        assert_eq!(
            session_models(&dir),
            expected
                .iter()
                .map(|(provider, model, rows)| (format!("{provider}/{model}"), input(*rows)))
                .collect::<Vec<_>>(),
            "{MOVED}"
        );
    }

    /// Usage under every kind of name, in every table a merge changes: a
    /// settled task with a labelled turn whose models spent under both
    /// providers, and the turn totals of the sessions.
    fn everything(dir: &StateDir) {
        record(dir, ANTHROPIC, OLD_ACCOUNT, MODEL);
        record(dir, ANTHROPIC, ACCOUNT, MODEL);
        let old = record(dir, OLD_PROVIDER, "", MODEL);
        let new = record(dir, PROVIDER, "", MODEL);
        record(dir, OLD_ENDPOINT, "", MODEL);
        record(dir, OLD_ENDPOINT, "", OTHER_MODEL);
        record(dir, ENDPOINT, "", MODEL);
        record_task(dir, old, OLD_PROVIDER, MODEL, &[PROVIDER]);
        record_task(dir, new, PROVIDER, MODEL, &[]);
    }

    #[test_case(&account(ANTHROPIC, OLD_ACCOUNT), &account(ANTHROPIC, ACCOUNT), None ; "an_account")]
    #[test_case(OLD_PROVIDER, PROVIDER, None ; "a_provider")]
    #[test_case(OLD_ENDPOINT, ENDPOINT, Some(MODEL) ; "some_models_of_an_endpoint")]
    fn an_undo_puts_back_every_row_the_merge_changed(from: &str, into: &str, model: Option<&str>) {
        let (_temp, dir) = state_dir();
        everything(&dir);
        let before = dump(&dir);
        let merged = merge(from, into, model).run(&dir).unwrap();
        assert_ne!(dump(&dir), before, "{MOVED}");

        let undone = undo_usage_merge(&dir, &merged.backup.unwrap(), false).unwrap();

        assert_eq!(dump(&dir), before, "{RESTORED}");
        assert_eq!((undone.from.as_str(), undone.into.as_str()), (into, from));
    }

    #[test]
    fn an_undo_refuses_rows_changed_since_unless_forced() {
        let (_temp, dir) = state_dir();
        everything(&dir);
        let before = dump(&dir);
        let backup = merge(OLD_PROVIDER, PROVIDER, None)
            .run(&dir)
            .unwrap()
            .backup
            .unwrap();
        record(&dir, PROVIDER, "", MODEL);
        let changed = dump(&dir);

        let refused = undo_usage_merge(&dir, &backup, false).unwrap_err();
        assert!(
            matches!(refused, UsageMergeError::Changed { .. }),
            "{refused}"
        );
        assert_eq!(dump(&dir), changed, "{UNTOUCHED}");

        undo_usage_merge(&dir, &backup, true).unwrap();
        let after = dump(&dir);
        assert_eq!(
            after["efficiency_turns"], before["efficiency_turns"],
            "{RESTORED}"
        );
        assert_eq!(
            after["efficiency_labels"], before["efficiency_labels"],
            "{RESTORED}"
        );
    }

    #[test]
    fn an_undo_that_does_not_fit_changes_nothing() {
        let (_temp, dir) = state_dir();
        everything(&dir);
        let backup = merge(OLD_PROVIDER, PROVIDER, None)
            .run(&dir)
            .unwrap()
            .backup
            .unwrap();
        let mut contents: Json = serde_json::from_slice(&std::fs::read(&backup).unwrap()).unwrap();
        let tables = contents["tables"].as_array_mut().unwrap();
        tables.last_mut().unwrap()["columns"] = Json::Array(Vec::new());
        std::fs::write(&backup, serde_json::to_vec(&contents).unwrap()).unwrap();
        let merged = dump(&dir);

        let error = undo_usage_merge(&dir, &backup, true).unwrap_err();

        assert!(matches!(error, UsageMergeError::Backup { .. }), "{error}");
        assert_eq!(dump(&dir), merged, "{UNTOUCHED}");
        assert!(backup.is_file());
    }

    #[test]
    fn an_undo_skips_the_rows_of_a_session_deleted_since() {
        let (_temp, dir) = state_dir();
        let mut both = session(OLD_PROVIDER, MODEL);
        both.add_model_usage(
            &format!("{PROVIDER}/{MODEL}"),
            LedgerPurpose::Chat,
            StoredTokenUsage {
                input: INPUT,
                ..StoredTokenUsage::default()
            },
        );
        SessionDatabase::open(&dir)
            .unwrap()
            .save(&both, None)
            .unwrap();
        record(&dir, OLD_PROVIDER, "", MODEL);
        let backup = merge(OLD_PROVIDER, PROVIDER, None)
            .run(&dir)
            .unwrap()
            .backup
            .unwrap();
        TestSession::delete(both.id, &dir).unwrap();

        undo_usage_merge(&dir, &backup, true).unwrap();

        assert_eq!(
            session_models(&dir),
            [(format!("{OLD_PROVIDER}/{MODEL}"), input(1))],
            "{RESTORED}"
        );
    }

    #[test]
    fn an_undone_backup_cannot_be_applied_again() {
        let (_temp, dir) = state_dir();
        record(&dir, OLD_PROVIDER, "", MODEL);
        let backup = merge(OLD_PROVIDER, PROVIDER, None)
            .run(&dir)
            .unwrap()
            .backup
            .unwrap();
        let name = backup.file_name().unwrap().to_owned();
        undo_usage_merge(&dir, std::path::Path::new(&name), false).unwrap();

        let again = undo_usage_merge(&dir, &backup, true).unwrap_err();

        assert!(
            matches!(&again, UsageMergeError::Backup { reason, .. } if reason == UNDONE_ALREADY),
            "{again}"
        );
        let mut undone = name.clone();
        undone.push(".undone");
        assert!(backup.with_file_name(undone).is_file(), "{RETIRED}");
    }

    #[test_case(".pending" ; "one_whose_merge_never_committed")]
    #[test_case(".undone" ; "one_undone_already")]
    fn an_undo_refuses_a_backup_it_cannot_apply(ending: &str) {
        let (_temp, dir) = state_dir();
        record(&dir, OLD_PROVIDER, "", MODEL);
        let backup = merge(OLD_PROVIDER, PROVIDER, None)
            .run(&dir)
            .unwrap()
            .backup
            .unwrap();
        let mut renamed = backup.as_os_str().to_owned();
        renamed.push(ending);
        std::fs::rename(&backup, &renamed).unwrap();

        let error = undo_usage_merge(&dir, std::path::Path::new(&renamed), true).unwrap_err();

        assert!(matches!(error, UsageMergeError::Backup { .. }), "{error}");
    }

    #[test]
    fn an_undo_refuses_a_file_outside_the_backups_directory() {
        let (_temp, dir) = state_dir();
        record(&dir, OLD_PROVIDER, "", MODEL);
        let backup = merge(OLD_PROVIDER, PROVIDER, None)
            .run(&dir)
            .unwrap()
            .backup
            .unwrap();
        let outside = TempDir::new().unwrap();
        let copy = outside.path().join(backup.file_name().unwrap());
        std::fs::copy(&backup, &copy).unwrap();

        let error = undo_usage_merge(&dir, &copy, true).unwrap_err();

        assert!(matches!(error, UsageMergeError::Backup { .. }), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn an_undo_refuses_a_symbolic_link() {
        let (_temp, dir) = state_dir();
        record(&dir, OLD_PROVIDER, "", MODEL);
        let backup = merge(OLD_PROVIDER, PROVIDER, None)
            .run(&dir)
            .unwrap()
            .backup
            .unwrap();
        let outside = TempDir::new().unwrap();
        let target = outside.path().join(backup.file_name().unwrap());
        std::fs::rename(&backup, &target).unwrap();
        symlink(&target, &backup).unwrap();

        let error = undo_usage_merge(&dir, &backup, true).unwrap_err();

        assert!(matches!(error, UsageMergeError::Backup { .. }), "{error}");
    }

    #[test]
    fn a_dry_run_changes_nothing_and_waits_for_no_writer() {
        let (_temp, dir) = state_dir();
        record(&dir, OLD_PROVIDER, "", MODEL);
        let before = dump(&dir);
        let writer = connection(&dir);
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();

        let planned = merge(OLD_PROVIDER, PROVIDER, None).plan(&dir).unwrap();

        writer.execute_batch("ROLLBACK").unwrap();
        assert_eq!(dump(&dir), before);
        assert_eq!(planned.backup, None);
        assert_eq!(planned.rows(), 2);
    }

    #[test_case(0, true, false ; "saves_its_spend_where_the_merge_moved_it")]
    #[test_case(0, true, true ; "saves_it_under_the_old_name_once_the_merge_is_undone")]
    #[test_case(LATER, false, false ; "of_a_session_begun_since_keeps_the_name_it_used")]
    fn a_session_running_through_a_merge(created_after: u64, moved: bool, undone: bool) {
        let (_temp, dir) = state_dir();
        let mut running = session(OLD_PROVIDER, MODEL);
        let mut database = SessionDatabase::open(&dir).unwrap();
        database.save(&running, None).unwrap();
        let backup = merge(OLD_PROVIDER, PROVIDER, None)
            .run(&dir)
            .unwrap()
            .backup
            .unwrap();
        if undone {
            undo_usage_merge(&dir, &backup, false).unwrap();
        }
        running.created_at += created_after;
        running.add_model_usage(
            &format!("{OLD_PROVIDER}/{MODEL}"),
            LedgerPurpose::Chat,
            StoredTokenUsage {
                input: INPUT,
                ..StoredTokenUsage::default()
            },
        );

        database.save(&running, None).unwrap();

        let provider = if moved && !undone {
            PROVIDER
        } else {
            OLD_PROVIDER
        };
        assert_eq!(
            session_models(&dir),
            [(format!("{provider}/{MODEL}"), input(2))],
            "{SAVED_WHERE_MOVED}"
        );
    }

    #[test]
    fn the_recorded_models_are_those_of_the_name_alone() {
        let (_temp, dir) = state_dir();
        record(&dir, ANTHROPIC, OLD_ACCOUNT, OTHER_MODEL);
        record(&dir, ANTHROPIC, OLD_ACCOUNT, MODEL);
        record(&dir, ANTHROPIC, ACCOUNT, ACCOUNT_MODEL);

        let database = SessionDatabase::open_read_only(&dir).unwrap();
        let models =
            recorded_models(&database, &subject(&account(ANTHROPIC, OLD_ACCOUNT))).unwrap();

        assert_eq!(models, [MODEL, OTHER_MODEL]);
    }
}
