//! Renames a custom provider of this machine's own, or follows the managing
//! hub's rename of one it defines. Its `providers.toml` table, saved
//! accounts, what a hub lends of it, history, stored model choices, and the
//! global `caudra.toml` all follow, and the old slug keeps resolving to the
//! new one through the rename log, so a model id written anywhere else
//! still works.

use std::collections::HashSet;
use std::env;
use std::sync::{LazyLock, Mutex, PoisonError};

use caudra_config::api_key::env_key;
use caudra_config::atomic_file::Locking;
use caudra_config::global_config_path;
use caudra_config::global_file::GlobalFileError;
use caudra_config::providers::{
    GlobalConfigRenamed, ProviderDef, ProvidersFile, ProvidersFileError, base_url_env_var,
    custom_api_key_env, custom_provider_slug, hub_defined, rename_provider_in_global_config,
};
use caudra_storage::provider_accounts::{
    SavedSelection, list_provider_accounts, lock_provider_account_edits, move_provider_accounts,
    pending_provider_account_rename, persist_saved_selection, try_lock_provider_account_edits,
    try_read_provider_account_selections, validate_provider_slug,
};
use caudra_storage::provider_rename::{
    PendingProviderRename, ProviderHistoryMoved, ProviderRenames, begin_provider_rename,
    end_provider_rename, forget_provider_rename, pending_provider_rename, provider_history_exists,
    provider_renames_generation, read_provider_renames, record_provider_rename,
    rename_provider_history,
};
use caudra_storage::{StateDir, StorageError};
use serde::Serialize;
use thiserror::Error;
use tracing::{info, warn};

use crate::provider_accounts::hub::{built_in, hub_assignments};
use crate::provider_accounts::invalidate;
use crate::provider_accounts::manage::{finish_stopped_rename, rename_follower};

/// Why a [`rename_provider`] failed. Only [`Self::PartlyRenamed`] leaves part
/// of the rename made, and the same rename again, or the next start, finishes it.
#[derive(Debug, Error)]
pub enum ProviderRenameError {
    #[error("`{0}` cannot name a provider: {1}")]
    Invalid(String, String),
    #[error("this machine's providers.toml has no custom provider named `{0}`")]
    UnknownProvider(String),
    #[error("`{0}` is a built-in provider, so it keeps its name")]
    BuiltinProvider(String),
    #[error("the managing hub defines `{0}`, so only the hub can rename it")]
    HubProvider(String),
    #[error("a provider already answers to `{0}`. Choose another name")]
    ProviderExists(String),
    #[error("saved accounts or history still name `{0}`. Choose another name")]
    NameInUse(String),
    #[error("the managing hub lends accounts for `{0}` to this machine, so it keeps its name")]
    Lent(String),
    #[error("the providers changed since they were read")]
    Stale,
    #[error(
        "this hub lends `{from}` to nodes, and they cannot take it as `{to}` because {reason}. Choose another name, or take the provider off those nodes first"
    )]
    StopsLending {
        from: String,
        to: String,
        reason: String,
    },
    #[error(
        "this machine cannot follow the managing hub's rename of `{from}` to `{to}` because {reason}"
    )]
    HubRenameCollides {
        from: String,
        to: String,
        reason: String,
    },
    #[error("an account of `{0}` is being renamed. Try again once it is done")]
    Busy(String),
    #[error("what this hub lends nodes did not follow the rename: {0}")]
    Lending(String),
    #[error("`{from}` was not fully renamed to `{to}` ({source}). Rename it again to finish")]
    PartlyRenamed {
        from: String,
        to: String,
        source: Box<ProviderRenameError>,
    },
    #[error(transparent)]
    File(#[from] ProvidersFileError),
    #[error(transparent)]
    GlobalConfig(#[from] GlobalFileError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// What a rename could not carry over by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderRenameWarning {
    /// The provider now reads the variable `to` where it read `from`.
    /// `set` when `from` holds a value in this process.
    EnvName { from: String, to: String, set: bool },
    /// The provider read its key from `name`, its old slug's variable, which
    /// the rename wrote as its `api_key = "{env:NAME}"`.
    KeyEnvWritten { name: String },
    /// A `[provider]` model filter of the global `caudra.toml` matches the
    /// old slug and not the new one, and a rename never rewrites a pattern.
    ModelFilter { key: String, pattern: String },
    /// `[agent.steering.models]` in the global `caudra.toml` keeps its entry
    /// `key` for the old slug, because the same model under the new slug
    /// has one already.
    SteeringKept { key: String },
    /// Rows the new slug already held a row of the same key for, which stay
    /// under the old one.
    HistoryKept { rows: usize },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProviderRenamed {
    pub warnings: Vec<ProviderRenameWarning>,
}

/// The rename log as last read, with its generation then, which every
/// change of the log moves once it committed, whichever process made it.
struct CachedRenames {
    generation: Option<u64>,
    renames: ProviderRenames,
}

static RENAMES: Mutex<Option<CachedRenames>> = Mutex::new(None);
static WARNED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Renames the custom provider `from` to `to` everywhere this machine names
/// it, once nothing refuses it and `admits` accepts it in `providers.toml`
/// as read, as a caller that checks the revision it was read at or what a
/// hub lends of it does. A rename that stopped finishes first; the same
/// rename again finishes it whatever the file holds. A stopped follow of the
/// managing hub's rename that cannot finish is dropped instead.
///
/// The pending record goes on disk first, then the rename log, then
/// `providers.toml`, the saved accounts, what a hub on this machine lends
/// nodes of it, the state database in one transaction, and the global
/// `caudra.toml`; the pending record goes last.
/// The log is written before the file names `to`, so an id naming `from`
/// resolves at every step.
pub fn rename_provider(
    dir: &StateDir,
    from: &str,
    to: &str,
    locking: Locking,
    admits: impl FnOnce(&ProvidersFile) -> Result<(), ProviderRenameError>,
) -> Result<ProviderRenamed, ProviderRenameError> {
    if let Ok(Some(pending)) = pending_provider_account_rename(dir) {
        finish_stopped_rename(dir, &pending.provider);
    }
    let _edits = lock_provider_account_edits(dir)?;
    if let Some(pending) = pending_provider_rename(dir)? {
        match finish(dir, locking, &pending) {
            Ok(renamed) if pending.from == from && pending.to == to => return Ok(renamed),
            Ok(_) => {}
            Err(error) if pending.from_hub => {
                warn!(from = %pending.from, to = %pending.to, %error, "dropped the managing hub's provider rename, which could not finish");
                end_provider_rename(dir)?;
            }
            Err(error) => return Err(error),
        }
    }
    let file = ProvidersFile::load()?;
    let def = refuse(dir, &file, from, to)?;
    admits(&file)?;
    if pending_provider_account_rename(dir)?.is_some_and(|pending| pending.provider == from) {
        return Err(ProviderRenameError::Busy(from.to_owned()));
    }
    if let Some(follower) = rename_follower() {
        follower
            .release_provider(dir, to)
            .map_err(|error| ProviderRenameError::Lending(error.to_string()))?;
    }
    let key_env = custom_api_key_env(from);
    let rename = PendingProviderRename {
        from: from.to_owned(),
        to: to.to_owned(),
        kept_key_env: (reads_implicit_key(&def) && holds_key(&key_env)).then_some(key_env),
        from_hub: false,
    };
    begin_provider_rename(dir, &rename)?;
    finish(dir, locking, &rename)
}

/// Follows the managing hub's rename of the provider it defines from `from`
/// to `to`: the saved accounts, history, stored model choices, and global
/// `caudra.toml` move as [`rename_provider`] moves them, and the old slug
/// keeps resolving, but `providers.toml` keeps no definition of the hub's.
/// A follow that stopped finishes as a rename does. Blocks on storage.
pub fn follow_hub_provider_rename_in(
    dir: &StateDir,
    from: &str,
    to: &str,
) -> Result<(), ProviderRenameError> {
    if let Ok(Some(pending)) = pending_provider_account_rename(dir) {
        finish_stopped_rename(dir, &pending.provider);
    }
    let _edits = lock_provider_account_edits(dir)?;
    if let Some(pending) = pending_provider_rename(dir)? {
        finish(dir, Locking::BestEffort, &pending)?;
    }
    let rename = PendingProviderRename {
        from: from.to_owned(),
        to: to.to_owned(),
        kept_key_env: None,
        from_hub: true,
    };
    begin_provider_rename(dir, &rename)?;
    finish(dir, Locking::BestEffort, &rename).map(drop)
}

/// Drops this machine's pin of one of the managing hub `hub`'s accounts of
/// the provider it defines as `slug`, for when this machine cannot tell
/// that the provider the hub defines by that slug is the one it pinned an
/// account of. Answers whether a pin went.
pub fn drop_hub_provider_pin(
    dir: &StateDir,
    hub: &str,
    slug: &str,
) -> Result<bool, ProviderRenameError> {
    let _edits = lock_provider_account_edits(dir)?;
    let pinned = matches!(
        try_read_provider_account_selections(dir)?.remove(slug),
        Some(SavedSelection::Hub { hub: pinned, .. }) if pinned == hub
    );
    if pinned {
        persist_saved_selection(dir, slug, &SavedSelection::default())?;
        invalidate(Some(slug));
        warn!(%hub, provider = %slug, "dropped the pin of the hub's account, as the hub may now define another provider by its slug");
    }
    Ok(pinned)
}

/// Finishes a provider rename a crash stopped, unless a change holds the
/// provider accounts now.
pub(crate) fn finish_stopped_provider_rename(dir: &StateDir) {
    let Ok(Some(_)) = pending_provider_rename(dir) else {
        return;
    };
    let Ok(Some(_edits)) = try_lock_provider_account_edits(dir) else {
        return;
    };
    match pending_provider_rename(dir) {
        Ok(Some(pending)) => {
            if let Err(error) = finish(dir, Locking::BestEffort, &pending) {
                warn!(from = %pending.from, to = %pending.to, %error, "could not finish a provider rename that stopped");
            }
        }
        Ok(None) => {}
        Err(error) => warn!(%error, "could not read a provider rename that stopped"),
    }
}

/// The slug a rename gave `slug` to, when one did. Warns once per process
/// for each slug it answers for.
pub fn renamed_provider(slug: &str) -> Option<String> {
    let to = {
        let dir = StateDir::resolve_without_create().ok();
        let generation = dir.as_ref().and_then(provider_renames_generation);
        let mut cached = RENAMES.lock().unwrap_or_else(PoisonError::into_inner);
        if cached
            .as_ref()
            .is_none_or(|cached| cached.generation != generation)
        {
            *cached = Some(CachedRenames {
                generation,
                renames: dir.as_ref().map(read_renames).unwrap_or_default(),
            });
        }
        cached
            .as_ref()
            .and_then(|cached| cached.renames.get(slug))
            .map(|renamed| renamed.to.clone())
    }?;
    if WARNED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(slug.to_owned())
    {
        warn!(from = %slug, %to, "a model id names a renamed provider; using its new name");
    }
    Some(to)
}

fn read_renames(dir: &StateDir) -> ProviderRenames {
    read_provider_renames(dir).unwrap_or_else(|error| {
        warn!(%error, "could not read the provider rename log");
        ProviderRenames::new()
    })
}

fn forget_cached_renames() {
    *RENAMES.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// `from`'s definition, once nothing refuses renaming it to `to`.
fn refuse(
    dir: &StateDir,
    file: &ProvidersFile,
    from: &str,
    to: &str,
) -> Result<ProviderDef, ProviderRenameError> {
    let invalid = |reason: String| ProviderRenameError::Invalid(to.to_owned(), reason);
    match custom_provider_slug(to) {
        Ok(slug) if slug == to => {}
        Ok(slug) => return Err(invalid(format!("write it as `{slug}`"))),
        Err(error) => return Err(invalid(error.to_string())),
    }
    validate_provider_slug(to).map_err(|error| invalid(error.to_string()))?;
    if built_in(from) {
        return Err(ProviderRenameError::BuiltinProvider(from.to_owned()));
    }
    let Some(def) = file.get(from).filter(|def| !def.is_accounts_only()) else {
        return Err(if hub_defined().contains_key(from) {
            ProviderRenameError::HubProvider(from.to_owned())
        } else {
            ProviderRenameError::UnknownProvider(from.to_owned())
        });
    };
    if from == to || taken(file, to) {
        return Err(ProviderRenameError::ProviderExists(to.to_owned()));
    }
    if !list_provider_accounts(dir, to)?.is_empty() || provider_history_exists(dir, to)? {
        return Err(ProviderRenameError::NameInUse(to.to_owned()));
    }
    if hub_assignments()
        .iter()
        .any(|assignment| assignment.provider == from)
    {
        return Err(ProviderRenameError::Lent(from.to_owned()));
    }
    Ok(def.clone())
}

fn taken(file: &ProvidersFile, slug: &str) -> bool {
    file.get(slug).is_some() || built_in(slug) || hub_defined().contains_key(slug)
}

fn reads_implicit_key(def: &ProviderDef) -> bool {
    def.api_key.is_none()
}

/// Whether `variable` holds a key where the provider reads it: in the
/// global environment, never a project's `.env`.
fn holds_key(variable: &str) -> bool {
    env_key(variable).is_ok_and(|key| key.is_some())
}

fn is_set(variable: &str) -> bool {
    env::var_os(variable).is_some_and(|value| !value.is_empty())
}

/// Runs every step of `rename` that is not done yet. While `providers.toml`
/// still names `from`, a provider that took `to` meanwhile drops the rename
/// as if it never began, and so does a follow of the managing hub's rename
/// that would move something of this machine's own onto the hub's provider.
/// Any failure after that keeps the pending record and answers
/// [`ProviderRenameError::PartlyRenamed`].
fn finish(
    dir: &StateDir,
    locking: Locking,
    rename: &PendingProviderRename,
) -> Result<ProviderRenamed, ProviderRenameError> {
    let PendingProviderRename {
        from,
        to,
        kept_key_env,
        from_hub,
    } = rename;
    let partly = |source: ProviderRenameError| ProviderRenameError::PartlyRenamed {
        from: from.clone(),
        to: to.clone(),
        source: Box::new(source),
    };
    let mut file = ProvidersFile::load().map_err(|error| partly(error.into()))?;
    if *from_hub && let Some(reason) = hub_collision(dir, &file, from, to).map_err(partly)? {
        end_provider_rename(dir).map_err(|error| partly(error.into()))?;
        return Err(ProviderRenameError::HubRenameCollides {
            from: from.clone(),
            to: to.clone(),
            reason,
        });
    }
    if !from_hub && file.get(from).is_some() && taken(&file, to) {
        forget_provider_rename(dir, from).map_err(|error| partly(error.into()))?;
        end_provider_rename(dir).map_err(|error| partly(error.into()))?;
        return Err(ProviderRenameError::ProviderExists(to.clone()));
    }
    let def = file.get(from).or_else(|| file.get(to)).cloned();
    record_provider_rename(dir, from, to).map_err(|error| partly(error.into()))?;
    let rest =
        (|| -> Result<(usize, ProviderHistoryMoved, GlobalConfigRenamed), ProviderRenameError> {
            if file.rename_provider(from, to, kept_key_env.as_deref())? {
                file.save_with(locking)?;
            }
            let provider_accounts = move_provider_accounts(dir, from, to)?;
            if !from_hub && let Some(follower) = rename_follower() {
                follower
                    .follow_provider(dir, from, to)
                    .map_err(|error| ProviderRenameError::Lending(error.to_string()))?;
            }
            let moved = rename_provider_history(dir, from, to)?;
            let global = match global_config_path() {
                Some(path) => rename_provider_in_global_config(&path, from, to)?,
                None => GlobalConfigRenamed::default(),
            };
            Ok((provider_accounts, moved, global))
        })();
    forget_cached_renames();
    invalidate(None);
    let (provider_accounts, moved, global) = rest.map_err(partly)?;
    let late = rename_provider_history(dir, from, to).map_err(|error| partly(error.into()))?;
    end_provider_rename(dir).map_err(|error| partly(error.into()))?;
    info!(
        %from,
        %to,
        from_hub,
        provider_accounts,
        rows = moved.rows + late.rows,
        usage_buckets = moved.usage_buckets + late.usage_buckets,
        state_rows = moved.state_rows + late.state_rows,
        kept = moved.kept,
        global_config = global.changed,
        "renamed a provider"
    );
    Ok(ProviderRenamed {
        warnings: warnings(rename, def.as_ref(), &global, moved.kept),
    })
}

/// Why this machine cannot follow the managing hub's rename of `from` to
/// `to` without moving something of its own onto the hub's provider.
fn hub_collision(
    dir: &StateDir,
    file: &ProvidersFile,
    from: &str,
    to: &str,
) -> Result<Option<String>, ProviderRenameError> {
    let defines = |slug: &str| file.get(slug).is_some_and(|def| !def.is_accounts_only());
    if defines(from) {
        return Ok(Some(format!("this machine defines `{from}` itself")));
    }
    if defines(to) {
        return Ok(Some(format!("this machine defines `{to}` itself")));
    }
    if file.get(from).is_some() && file.get(to).is_some() {
        return Ok(Some(format!(
            "this machine's providers.toml has tables for both `{from}` and `{to}`"
        )));
    }
    let saved_under_to: HashSet<String> = list_provider_accounts(dir, to)?
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    let both: Vec<String> = list_provider_accounts(dir, from)?
        .into_iter()
        .map(|(name, _)| name.to_string())
        .filter(|name| saved_under_to.contains(name))
        .collect();
    Ok((!both.is_empty()).then(|| {
        format!(
            "this machine saves accounts named {} under both `{from}` and `{to}`",
            both.join(", ")
        )
    }))
}

fn warnings(
    rename: &PendingProviderRename,
    def: Option<&ProviderDef>,
    global: &GlobalConfigRenamed,
    kept: usize,
) -> Vec<ProviderRenameWarning> {
    let PendingProviderRename {
        from,
        to,
        kept_key_env,
        ..
    } = rename;
    let mut warnings = Vec::new();
    if let Some(name) = kept_key_env {
        warnings.push(ProviderRenameWarning::KeyEnvWritten { name: name.clone() });
    } else if def.is_some_and(reads_implicit_key) {
        let from = custom_api_key_env(from);
        warnings.push(ProviderRenameWarning::EnvName {
            set: holds_key(&from),
            from,
            to: custom_api_key_env(to),
        });
    }
    let base_url = base_url_env_var(from);
    if is_set(&base_url) {
        warnings.push(ProviderRenameWarning::EnvName {
            from: base_url,
            to: base_url_env_var(to),
            set: true,
        });
    }
    warnings.extend(global.model_filters.iter().map(|(key, pattern)| {
        ProviderRenameWarning::ModelFilter {
            key: key.clone(),
            pattern: pattern.clone(),
        }
    }));
    warnings.extend(
        global
            .steering_kept
            .iter()
            .map(|key| ProviderRenameWarning::SteeringKept { key: key.clone() }),
    );
    if kept > 0 {
        warnings.push(ProviderRenameWarning::HistoryKept { rows: kept });
    }
    warnings
}

/// `providers.toml`, the global `caudra.toml`, and the state directory live
/// where the whole test run shares them, so these run in a child of the test
/// binary with its own.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::thread;

    use caudra_config::config_file::CONFIG_VERSION;
    use caudra_config::providers::{PROVIDERS_FILE, Protocol, ProviderAccountDef};
    use caudra_storage::auth::ProviderCredentials;
    use caudra_storage::model::{
        persist_model_for_every_mode, read_favorites, read_model, set_favorite,
    };
    use caudra_storage::paths;
    use caudra_storage::provider_accounts::{
        AccountIdentity, ProviderAccountId, ProviderAccountName, SavedSelection,
        StoredProviderAccount, StoredSecret, persist_saved_selection, read_saved_selection,
        save_provider_account,
    };
    use caudra_storage::sessions::StoredMode;
    use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::Model;
    use caudra_config::api_key::ApiKeySetting;

    const CHILD_ENV: &str = "CAUDRA_TEST_PROVIDER_RENAME";
    /// What the child's test harness prints once it ran the one test it
    /// names, which a misspelt name would not.
    const RAN_ONE: &str = "1 passed";
    const FROM: &str = "ninfer-4090";
    const TO: &str = "ninfer";
    const SPARE: &str = "spare";
    const ELSEWHERE: &str = "elsewhere";
    const BUILTIN: &str = "anthropic";
    const MODEL: &str = "qwen3";
    const ACCOUNT: &str = "home";
    const ACCOUNT_KEY_ENV: &str = "CAUDRA_TEST_NINFER_KEY";
    const OLD_KEY_ENV: &str = "NINFER_4090_API_KEY";
    const NEW_KEY_ENV: &str = "NINFER_API_KEY";
    const OLD_BASE_URL_ENV: &str = "NINFER_4090_BASE_URL";
    const KEY: &str = "sk-test";
    const COMMENT: &str = "# the 4090 box";
    const FILTER: &str = "ninfer-4090/*";
    const HUB: &str = "node_38phrs88j1p40fz73ewyzqpehv";

    /// Runs `body` in a child of this test binary that runs only the test
    /// calling it, named by the test harness's thread.
    fn in_own_config(body: impl FnOnce(&StateDir)) {
        let Some(root) = env::var_os(CHILD_ENV) else {
            let root = TempDir::new().unwrap();
            let test = thread::current().name().unwrap().to_owned();
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", &test, "--nocapture"])
                .env(CHILD_ENV, root.path())
                .env("HOME", root.path())
                .env("XDG_CONFIG_HOME", root.path().join("config"))
                .env("XDG_STATE_HOME", root.path().join("state"))
                .env_remove(OLD_KEY_ENV)
                .env_remove(OLD_BASE_URL_ENV)
                .env_remove("CAUDRA_NAMESPACE")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(RAN_ONE),
                "{output:?}"
            );
            return;
        };
        assert!(PathBuf::from(root).exists());
        let mut file = ProvidersFile::load().unwrap();
        for slug in [FROM, SPARE] {
            file.upsert(
                slug.to_owned(),
                ProviderDef {
                    protocol: Some(Protocol::Openai),
                    base_url: Some(format!("http://{slug}.lan/v1")),
                    ..ProviderDef::default()
                },
            )
            .unwrap();
        }
        file.upsert_provider_account(
            FROM,
            &ProviderAccountDef {
                name: ACCOUNT.to_owned(),
                api_key: Some(ApiKeySetting::env(ACCOUNT_KEY_ENV)),
                fallback: false,
                lend_only: false,
            },
        )
        .unwrap();
        file.set_provider_order(&[FROM.to_owned(), SPARE.to_owned()])
            .unwrap();
        file.save().unwrap();
        let path = paths::config_dir_path().unwrap().join(PROVIDERS_FILE);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            text.replace(&format!("[{FROM}]"), &format!("{COMMENT}\n[{FROM}]")),
        )
        .unwrap();
        fs::write(
            global_config_path().unwrap(),
            format!(
                "version = {CONFIG_VERSION}\n[provider]\ndefault_model = \"{FROM}/{MODEL}\"\nallowed_models = [\"{FILTER}\"]\n"
            ),
        )
        .unwrap();
        body(&StateDir::resolve().unwrap());
    }

    fn spec(slug: &str) -> String {
        format!("{slug}/{MODEL}")
    }

    /// A saved key, a turn of usage, a favorite and the selected model, all
    /// naming [`FROM`].
    fn record(dir: &StateDir) {
        save_account(dir, FROM);
        UsageLedger::open(dir)
            .unwrap()
            .record(&TurnUsage {
                provider: FROM.to_owned(),
                provider_account: ACCOUNT.to_owned(),
                model: MODEL.to_owned(),
                cwd: String::new(),
                purpose: LedgerPurpose::Chat,
                input: 1,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost: None,
                subscription: false,
            })
            .unwrap();
        set_favorite(dir, &spec(FROM), true).unwrap();
        persist_model_for_every_mode(dir, &spec(FROM));
    }

    fn save_account(dir: &StateDir, slug: &str) {
        save_provider_account(
            dir,
            &ProviderAccountId::new(slug, ProviderAccountName::new(ACCOUNT).unwrap()),
            &StoredProviderAccount {
                secret: StoredSecret::ApiKey(ProviderCredentials {
                    api_key: KEY.to_owned(),
                    host: None,
                    origin: None,
                }),
                identity: AccountIdentity::default(),
                created_at: 0,
            },
        )
        .unwrap();
    }

    fn rename(
        dir: &StateDir,
        from: &str,
        to: &str,
    ) -> Result<ProviderRenamed, ProviderRenameError> {
        rename_provider(dir, from, to, Locking::BestEffort, |_| Ok(()))
    }

    /// Everything [`record`] and [`in_own_config`] wrote names [`TO`] and
    /// nothing names [`FROM`].
    fn assert_renamed(dir: &StateDir) {
        let file = ProvidersFile::load().unwrap();
        assert!(file.get(FROM).is_none());
        let def = file.get(TO).unwrap();
        assert_eq!(def.accounts[0].name, ACCOUNT);
        assert_eq!(file.provider_order(), [TO, SPARE]);
        let text =
            fs::read_to_string(paths::config_dir_path().unwrap().join(PROVIDERS_FILE)).unwrap();
        assert!(text.contains(&format!("{COMMENT}\n[{TO}]")), "{text}");
        assert_eq!(list_provider_accounts(dir, FROM).unwrap().len(), 0);
        assert_eq!(list_provider_accounts(dir, TO).unwrap().len(), 1);
        assert!(!provider_history_exists(dir, FROM).unwrap());
        assert!(provider_history_exists(dir, TO).unwrap());
        assert_eq!(read_favorites(dir), [spec(TO)]);
        assert_eq!(read_model(dir, StoredMode::Plan), Some(spec(TO)));
        let global = fs::read_to_string(global_config_path().unwrap()).unwrap();
        assert!(
            global.contains(&format!("default_model = \"{}\"", spec(TO))),
            "{global}"
        );
        assert!(
            global.contains(FILTER),
            "a filter is never rewritten: {global}"
        );
        assert_eq!(read_provider_renames(dir).unwrap()[FROM].to, TO);
        assert_eq!(pending_provider_rename(dir).unwrap(), None);
        assert_eq!(&*Model::from_spec(&spec(FROM)).unwrap().provider, TO);
    }

    #[test]
    fn a_rename_moves_every_place_that_names_the_provider() {
        in_own_config(|dir| {
            record(dir);

            let renamed = rename(dir, FROM, TO).unwrap();

            assert_renamed(dir);
            assert_eq!(
                renamed.warnings,
                [
                    ProviderRenameWarning::EnvName {
                        from: OLD_KEY_ENV.to_owned(),
                        to: NEW_KEY_ENV.to_owned(),
                        set: false,
                    },
                    ProviderRenameWarning::ModelFilter {
                        key: "allowed_models".to_owned(),
                        pattern: FILTER.to_owned(),
                    },
                ]
            );
        });
    }

    #[test]
    fn a_key_read_by_the_old_slug_is_written_down() {
        in_own_config(|dir| {
            // SAFETY: the child runs this one test alone, on this thread.
            unsafe { env::set_var(OLD_KEY_ENV, KEY) };

            let renamed = rename(dir, FROM, TO).unwrap();

            let file = ProvidersFile::load().unwrap();
            assert_eq!(
                file.get(TO)
                    .unwrap()
                    .api_key
                    .as_ref()
                    .and_then(ApiKeySetting::env_name),
                Some(OLD_KEY_ENV)
            );
            assert_eq!(
                renamed.warnings[0],
                ProviderRenameWarning::KeyEnvWritten {
                    name: OLD_KEY_ENV.to_owned()
                }
            );
        });
    }

    fn hub_pin() -> SavedSelection {
        SavedSelection::Hub {
            hub: HUB.to_owned(),
            provider_account: ProviderAccountName::new(ACCOUNT).unwrap(),
        }
    }

    /// The managing hub defines [`FROM`], so `providers.toml` holds at most
    /// the node's own accounts of it. Following the hub's rename moves
    /// those, the node's history, its pin of the hub's account, and its
    /// global `caudra.toml`, and never writes the hub's definition.
    #[test_case(true ; "with_own_accounts")]
    #[test_case(false ; "without_a_table")]
    fn a_hub_provider_rename_moves_the_nodes_state_and_no_definition(own_accounts: bool) {
        in_own_config(|dir| {
            let mut file = ProvidersFile::load().unwrap();
            let accounts = file.get(FROM).unwrap().accounts.clone();
            file.remove(FROM);
            if own_accounts {
                file.upsert(
                    FROM.to_owned(),
                    ProviderDef {
                        accounts,
                        ..ProviderDef::default()
                    },
                )
                .unwrap();
            }
            file.save().unwrap();
            record(dir);
            persist_saved_selection(dir, FROM, &hub_pin()).unwrap();

            follow_hub_provider_rename_in(dir, FROM, TO).unwrap();

            let file = ProvidersFile::load().unwrap();
            assert!(file.get(FROM).is_none());
            assert_eq!(
                file.get(TO).map(ProviderDef::is_accounts_only),
                own_accounts.then_some(true)
            );
            assert_eq!(file.provider_order(), [TO, SPARE]);
            assert_eq!(list_provider_accounts(dir, TO).unwrap().len(), 1);
            assert!(!provider_history_exists(dir, FROM).unwrap());
            assert_eq!(read_favorites(dir), [spec(TO)]);
            assert_eq!(read_model(dir, StoredMode::Plan), Some(spec(TO)));
            assert_eq!(read_saved_selection(dir, TO), hub_pin());
            assert_eq!(read_saved_selection(dir, FROM), SavedSelection::default());
            let global = fs::read_to_string(global_config_path().unwrap()).unwrap();
            assert!(
                global.contains(&format!("default_model = \"{}\"", spec(TO))),
                "{global}"
            );
            assert_eq!(renamed_provider(FROM).as_deref(), Some(TO));
            assert_eq!(pending_provider_rename(dir).unwrap(), None);
        });
    }

    enum Collision {
        OwnFrom,
        OwnTo,
        BothTables,
        SameAccount,
    }

    fn accounts_only(accounts: Vec<ProviderAccountDef>) -> ProviderDef {
        ProviderDef {
            accounts,
            ..ProviderDef::default()
        }
    }

    /// The managing hub renames [`FROM`] to [`TO`] while this machine keeps
    /// something of its own under one of them. Following would move it
    /// onto the hub's provider, so nothing moves and no record is left to
    /// stop a later rename.
    #[test_case(Collision::OwnFrom ; "own_from")]
    #[test_case(Collision::OwnTo ; "own_to")]
    #[test_case(Collision::BothTables ; "both_tables")]
    #[test_case(Collision::SameAccount ; "same_account")]
    fn a_hub_rename_onto_what_this_machine_keeps_of_its_own_moves_nothing(collision: Collision) {
        in_own_config(|dir| {
            record(dir);
            let mut file = ProvidersFile::load().unwrap();
            let accounts = file.get(FROM).unwrap().accounts.clone();
            let spare = file.get(SPARE).unwrap().clone();
            match collision {
                Collision::OwnFrom => {}
                Collision::OwnTo => {
                    file.remove(FROM);
                    file.upsert(TO.to_owned(), spare).unwrap();
                }
                Collision::BothTables => {
                    file.upsert(FROM.to_owned(), accounts_only(accounts.clone()))
                        .unwrap();
                    file.upsert(TO.to_owned(), accounts_only(accounts)).unwrap();
                }
                Collision::SameAccount => {
                    file.remove(FROM);
                    save_account(dir, TO);
                }
            }
            file.save().unwrap();
            let providers_path = paths::config_dir_path().unwrap().join(PROVIDERS_FILE);
            let providers = fs::read_to_string(&providers_path).unwrap();
            let global = fs::read_to_string(global_config_path().unwrap()).unwrap();

            let followed = follow_hub_provider_rename_in(dir, FROM, TO);

            assert!(
                matches!(followed, Err(ProviderRenameError::HubRenameCollides { .. })),
                "{followed:?}"
            );
            assert_eq!(fs::read_to_string(&providers_path).unwrap(), providers);
            assert_eq!(
                fs::read_to_string(global_config_path().unwrap()).unwrap(),
                global
            );
            assert_eq!(list_provider_accounts(dir, FROM).unwrap().len(), 1);
            assert!(provider_history_exists(dir, FROM).unwrap());
            assert_eq!(read_favorites(dir), [spec(FROM)]);
            assert_eq!(read_provider_renames(dir).unwrap(), ProviderRenames::new());
            assert_eq!(pending_provider_rename(dir).unwrap(), None);
        });
    }

    #[test]
    fn a_hub_rename_that_cannot_finish_never_stops_a_rename_of_this_machines_own() {
        in_own_config(|dir| {
            record(dir);
            begin_provider_rename(
                dir,
                &PendingProviderRename {
                    from: SPARE.to_owned(),
                    to: ELSEWHERE.to_owned(),
                    kept_key_env: None,
                    from_hub: true,
                },
            )
            .unwrap();

            rename(dir, FROM, TO).unwrap();

            assert_renamed(dir);
            assert!(ProvidersFile::load().unwrap().get(SPARE).is_some());
        });
    }

    fn refusal(error: &ProviderRenameError) -> &'static str {
        match error {
            ProviderRenameError::Invalid(..) => "invalid",
            ProviderRenameError::UnknownProvider(_) => "unknown",
            ProviderRenameError::BuiltinProvider(_) => "builtin",
            ProviderRenameError::ProviderExists(_) => "exists",
            ProviderRenameError::NameInUse(_) => "in_use",
            ProviderRenameError::Stale => "stale",
            _ => "other",
        }
    }

    #[test]
    fn refused_renames_change_nothing() {
        in_own_config(|dir| {
            record(dir);
            let used = "used";
            set_favorite(dir, &spec(used), true).unwrap();
            UsageLedger::open(dir)
                .unwrap()
                .record(&TurnUsage {
                    provider: used.to_owned(),
                    provider_account: String::new(),
                    model: MODEL.to_owned(),
                    cwd: String::new(),
                    purpose: LedgerPurpose::Chat,
                    input: 1,
                    output: 0,
                    cache_creation: 0,
                    cache_read: 0,
                    cost: None,
                    subscription: false,
                })
                .unwrap();
            let before =
                fs::read_to_string(paths::config_dir_path().unwrap().join(PROVIDERS_FILE)).unwrap();

            let refused: Vec<&str> = [
                (FROM, "Ninfer"),
                (FROM, "version"),
                (FROM, FROM),
                ("absent", TO),
                (BUILTIN, TO),
                (FROM, SPARE),
                (FROM, "openai"),
                (FROM, used),
            ]
            .into_iter()
            .map(|(from, to)| refusal(&rename(dir, from, to).unwrap_err()))
            .chain([refusal(
                &rename_provider(dir, FROM, TO, Locking::BestEffort, |_| {
                    Err(ProviderRenameError::Stale)
                })
                .unwrap_err(),
            )])
            .collect();

            assert_eq!(
                refused,
                [
                    "invalid", "invalid", "exists", "unknown", "builtin", "exists", "exists",
                    "in_use", "stale"
                ]
            );
            let after =
                fs::read_to_string(paths::config_dir_path().unwrap().join(PROVIDERS_FILE)).unwrap();
            assert_eq!(after, before);
            assert_eq!(read_provider_renames(dir).unwrap(), ProviderRenames::new());
            assert_eq!(pending_provider_rename(dir).unwrap(), None);
        });
    }

    /// Does the first `steps` steps of the rename the way a process that
    /// stopped after them would have left it.
    fn stop_after(dir: &StateDir, steps: usize) {
        let rename = PendingProviderRename {
            from: FROM.to_owned(),
            to: TO.to_owned(),
            kept_key_env: None,
            from_hub: false,
        };
        let all: [&dyn Fn(); 6] = [
            &|| begin_provider_rename(dir, &rename).unwrap(),
            &|| record_provider_rename(dir, FROM, TO).unwrap(),
            &|| {
                let mut file = ProvidersFile::load().unwrap();
                assert!(file.rename_provider(FROM, TO, None).unwrap());
                file.save().unwrap();
            },
            &|| {
                move_provider_accounts(dir, FROM, TO).unwrap();
            },
            &|| {
                rename_provider_history(dir, FROM, TO).unwrap();
            },
            &|| {
                rename_provider_in_global_config(&global_config_path().unwrap(), FROM, TO).unwrap();
            },
        ];
        for step in &all[..steps] {
            step();
        }
    }

    #[test_case(1 ; "begun")]
    #[test_case(2 ; "logged")]
    #[test_case(3 ; "file_renamed")]
    #[test_case(4 ; "accounts_moved")]
    #[test_case(5 ; "history_moved")]
    #[test_case(6 ; "global_config_renamed")]
    fn the_same_rename_again_finishes_one_that_stopped(steps: usize) {
        in_own_config(|dir| {
            record(dir);
            stop_after(dir, steps);
            assert!(pending_provider_rename(dir).unwrap().is_some());

            rename_provider(dir, FROM, TO, Locking::BestEffort, |_| {
                Err(ProviderRenameError::Stale)
            })
            .unwrap();

            assert_renamed(dir);
        });
    }

    #[test_case(1 ; "begun")]
    #[test_case(3 ; "file_renamed")]
    #[test_case(5 ; "history_moved")]
    fn the_next_start_finishes_a_rename_that_stopped(steps: usize) {
        in_own_config(|dir| {
            record(dir);
            stop_after(dir, steps);

            finish_stopped_provider_rename(dir);

            assert_renamed(dir);
        });
    }

    /// Another process renamed the provider: this one's cached log reads
    /// again once `providers.toml` changed.
    #[test]
    fn a_rename_another_process_made_resolves_here() {
        in_own_config(|dir| {
            assert_eq!(renamed_provider(FROM), None);
            assert_eq!(&*Model::from_spec(&spec(FROM)).unwrap().provider, FROM);

            stop_after(dir, 3);

            assert_eq!(renamed_provider(FROM).as_deref(), Some(TO));
            assert_eq!(&*Model::from_spec(&spec(FROM)).unwrap().provider, TO);
            assert_eq!(&*Model::from_spec(&spec(TO)).unwrap().provider, TO);
        });
    }

    /// A follow of the managing hub's rename in another process changes
    /// the state database alone: this one's cached log reads again all the
    /// same.
    #[test]
    fn a_rename_logged_in_the_database_alone_resolves_here() {
        in_own_config(|dir| {
            let path = paths::config_dir_path().unwrap().join(PROVIDERS_FILE);
            let providers = fs::read_to_string(&path).unwrap();
            assert_eq!(renamed_provider(FROM), None);

            record_provider_rename(dir, FROM, TO).unwrap();

            assert_eq!(fs::read_to_string(&path).unwrap(), providers);
            assert_eq!(renamed_provider(FROM).as_deref(), Some(TO));
        });
    }

    /// A provider that took the new name before a stopped rename changed
    /// the file wins: the rename is dropped.
    #[test]
    fn a_stopped_rename_whose_name_was_taken_is_dropped() {
        in_own_config(|dir| {
            stop_after(dir, 2);
            let mut file = ProvidersFile::load().unwrap();
            file.upsert(TO.to_owned(), file.get(SPARE).unwrap().clone())
                .unwrap();
            file.save().unwrap();

            let retried = rename(dir, FROM, TO);

            assert!(
                matches!(retried, Err(ProviderRenameError::ProviderExists(_))),
                "{retried:?}"
            );
            assert_eq!(pending_provider_rename(dir).unwrap(), None);
            assert_eq!(read_provider_renames(dir).unwrap(), ProviderRenames::new());
            assert!(ProvidersFile::load().unwrap().get(FROM).is_some());
        });
    }
}
