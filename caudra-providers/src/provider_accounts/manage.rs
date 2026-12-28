//! Changes the user makes to a provider's provider accounts, shared by `caudra auth`,
//! `/providers`, and the hub's `manage/provider_accounts`. Each keeps the stored
//! credential, its quota readings, the `providers.toml` entry, and the saved
//! selection in step, then makes every routed provider of the slug re-read
//! its pool. Each holds [`lock_provider_account_edits`] while it writes, so a change
//! checked against an [`provider_accounts_revision`] in one process cannot interleave
//! with another process's.

use std::collections::{BTreeMap, HashSet};
use std::error::Error as StdError;
use std::fmt::Write;
use std::sync::{Arc, PoisonError, RwLock};

use caudra_config::atomic_file::Locking;
use caudra_config::providers::{
    MIN_PROVIDER_ORDER, ProviderAccountDef, ProviderAccountsConfigError, ProvidersConfig,
    ProvidersFile, ProvidersFileError, QuotaWindowName, SwitchStrategy, SwitchingDef,
};
use caudra_storage::private_file::FileRevision;
use caudra_storage::provider_accounts::{
    HistoryMoved, PendingRename, ProviderAccountId, ProviderAccountName, ProviderAccountSelection,
    SavedSelection, begin_provider_account_rename, delete_provider_account,
    delete_provider_account_health, end_provider_account_rename, load_provider_account,
    lock_provider_account_edits, pending_provider_account_rename,
    persist_provider_account_selection, persist_saved_selection, read_provider_account_selection,
    try_lock_provider_account_edits, try_read_provider_account_selections,
};
use caudra_storage::{StateDir, StorageError};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::{error, info, warn};

use super::registry::{
    PoolStatus, ProviderAccountKind, ProviderAccountStatus, follow_rename, invalidate,
    listed_providers, pool_status,
};
use crate::AgentError;
use crate::endpoint_usage::rename_account_history;

const REVISION_SEPARATOR: &[u8] = &[0];

/// One change of a provider's provider accounts, as the hub's `manage/provider_accounts` asks
/// for it. Each `None` keeps what is there.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PoolChange {
    /// A hub's provider account is pinned by its hub and the hub's own name for it.
    pub selection: Option<SavedSelection>,
    pub strategy: Option<SwitchStrategy>,
    pub switch_below: Option<u8>,
    pub prefer_below: Option<u8>,
    /// `Some(None)` watches every window.
    pub windows: Option<Option<Vec<QuotaWindowName>>>,
    /// Every [`orderable`] provider account, first to last.
    pub order: Option<Vec<String>>,
    pub fallback: BTreeMap<String, bool>,
    /// Each named saved provider account's `lend_only`.
    pub lend_only: BTreeMap<String, bool>,
}

impl PoolChange {
    fn switching(&self) -> bool {
        self.strategy.is_some()
            || self.switch_below.is_some()
            || self.prefer_below.is_some()
            || self.windows.is_some()
    }

    /// Refuses what `pool` cannot take, before anything is written:
    /// thresholds out of order, a pin of a provider account it lacks or that is not
    /// [`pinnable`] or is lend only, an order that is not every saved
    /// provider account once, `fallback` on what is not a saved key, `lend_only` on
    /// what `caudra auth login` did not save, and the `saved` selection, or
    /// the one the change saves, left on a provider account the change makes lend
    /// only. `--account` and `CAUDRA_ACCOUNT` save nothing, so they never
    /// count.
    pub fn check(&self, pool: &PoolStatus, saved: &SavedSelection) -> Result<(), PoolChangeError> {
        let provider = &pool.provider;
        if self.switching() {
            SwitchingDef {
                strategy: self.strategy.unwrap_or(pool.strategy),
                switch_below: self.switch_below.unwrap_or(pool.switch_below),
                prefer_below: self.prefer_below.unwrap_or(pool.prefer_below),
                windows: self.windows.clone().unwrap_or_else(|| pool.windows.clone()),
            }
            .validate(provider)?;
        }
        let provider_account = |name: &str| {
            pool.provider_accounts
                .iter()
                .find(|provider_account| provider_account.name == name)
                .ok_or_else(|| PoolChangeError::UnknownProviderAccount {
                    provider: provider.clone(),
                    name: name.to_owned(),
                })
        };
        if let Some(pin) = &self.selection
            && *pin != SavedSelection::default()
        {
            let pinned = pool
                .provider_accounts
                .iter()
                .find(|provider_account| provider_account.pin().as_ref() == Some(pin))
                .ok_or_else(|| PoolChangeError::UnknownProviderAccount {
                    provider: provider.clone(),
                    name: pin.to_string(),
                })?;
            if pinned.lend_only && self.lend_only.get(&pinned.name) != Some(&false) {
                return Err(PoolChangeError::LendOnly {
                    provider: provider.clone(),
                    name: pinned.name.clone(),
                });
            }
            if !pinnable(pinned) {
                let name = pinned.name.clone();
                return Err(match pinned.kind {
                    ProviderAccountKind::HubUnreachable => PoolChangeError::Unreachable {
                        provider: provider.clone(),
                        name,
                    },
                    _ => PoolChangeError::SignedOut {
                        provider: provider.clone(),
                        name,
                    },
                });
            }
        }
        if let Some(order) = &self.order {
            let mut seen = HashSet::new();
            for name in order {
                let listed = provider_account(name)?;
                if listed.hub_provider_account.is_some() {
                    return Err(PoolChangeError::HubProviderAccount {
                        provider: provider.clone(),
                        name: name.clone(),
                    });
                }
                if !orderable(listed) {
                    return Err(PoolChangeError::NotOrderable {
                        provider: provider.clone(),
                        name: name.clone(),
                    });
                }
                if !seen.insert(name.as_str()) {
                    return Err(PoolChangeError::Repeated { name: name.clone() });
                }
            }
            if pool.provider_accounts.iter().any(|provider_account| {
                orderable(provider_account) && !seen.contains(provider_account.name.as_str())
            }) {
                return Err(PoolChangeError::Stale);
            }
        }
        for name in self.fallback.keys() {
            if !takes_fallback(provider_account(name)?) {
                return Err(PoolChangeError::NotAKey {
                    provider: provider.clone(),
                    name: name.clone(),
                });
            }
        }
        let pinned = self.selection.as_ref().unwrap_or(saved);
        for (name, lend_only) in &self.lend_only {
            let listed = provider_account(name)?;
            let takes = match lend_only {
                true => takes_lend_only(listed),
                false => orderable(listed),
            };
            if !takes {
                return Err(PoolChangeError::NotSaved {
                    provider: provider.clone(),
                    name: name.clone(),
                });
            }
            if *lend_only && listed.pin().as_ref() == Some(pinned) {
                return Err(PoolChangeError::PinnedLendOnly {
                    provider: provider.clone(),
                    name: name.clone(),
                });
            }
        }
        Ok(())
    }
}

/// Why a [`change_pool`], [`change_provider_order`] or [`rename_provider_account`]
/// failed. Only [`Self::PartlySaved`], [`Self::PartlyRenamed`] and
/// [`Self::LendingKept`] leave part of the change made.
#[derive(Debug, Error)]
pub enum PoolChangeError {
    #[error("the provider accounts changed since they were read")]
    Stale,
    #[error("no provider named `{0}` has accounts here")]
    UnknownProvider(String),
    #[error("{provider} has no account named `{name}`")]
    UnknownProviderAccount { provider: String, name: String },
    #[error("{provider} account `{name}` is signed out, so it cannot be pinned")]
    SignedOut { provider: String, name: String },
    #[error(
        "{provider} account `{name}` is lent by a hub this machine cannot reach, so it cannot be pinned"
    )]
    Unreachable { provider: String, name: String },
    #[error(
        "{provider} account `{name}` is lent by a hub, so it is always tried after this machine's own"
    )]
    HubProviderAccount { provider: String, name: String },
    #[error("{provider} account `{name}` is not a saved account, so it is always tried after them")]
    NotOrderable { provider: String, name: String },
    #[error("the order lists `{name}` more than once")]
    Repeated { name: String },
    #[error("a conversation moves across two providers or more, so name at least two, or none")]
    TooFewProviders,
    #[error("{provider} account `{name}` is not a saved API key, so it takes no fallback")]
    NotAKey { provider: String, name: String },
    #[error(
        "{provider} account `{name}` is lend only, so this machine's sessions never use it and it cannot be pinned"
    )]
    LendOnly { provider: String, name: String },
    #[error(
        "{provider} account `{name}` is pinned here, so it cannot be lend only. Switch to Auto or pin another account first"
    )]
    PinnedLendOnly { provider: String, name: String },
    #[error(
        "{provider} account `{name}` is not a saved account, so it cannot be lend only. Save it with `caudra auth login` first"
    )]
    NotSaved { provider: String, name: String },
    #[error("{provider} already has an account named `{name}`. Choose another name")]
    ProviderAccountExists { provider: String, name: String },
    /// Everything else follows the rename, but the nodes a hub lends the
    /// provider account to still hold it by its old name.
    #[error(
        "{provider} account `{from}` is now `{to}`, but the nodes this hub lent it to still name it `{from}` ({reason}). Assign `{to}` to them again"
    )]
    LendingKept {
        provider: String,
        from: String,
        to: String,
        reason: String,
    },
    /// Nodes a hub once gave `name` still hold it, so nothing was renamed.
    #[error(
        "{provider} account `{name}` cannot be taken off the nodes this hub gave it ({reason}), so nothing was renamed"
    )]
    LendingUnreleased {
        provider: String,
        name: String,
        reason: String,
    },
    /// A rename stopped after its first change. The next rename finishes it.
    #[error(
        "{provider} account `{from}` was not fully renamed to `{to}` ({source}). Rename it again to finish"
    )]
    PartlyRenamed {
        provider: String,
        from: String,
        to: String,
        source: Box<PoolChangeError>,
    },
    #[error(transparent)]
    Switching(#[from] ProviderAccountsConfigError),
    #[error(transparent)]
    File(#[from] ProvidersFileError),
    #[error(transparent)]
    Selection(#[from] StorageError),
    /// The selection failed after `providers.toml` took the rest of the
    /// change, and putting the file back failed too.
    #[error("the selection was not saved, but providers.toml kept the rest of the change: {0}")]
    PartlySaved(StorageError),
    #[error(transparent)]
    Pool(#[from] AgentError),
}

/// What a remote editor names the provider accounts at: one hash over
/// `providers.toml` as `file` read it, none when it did not load, and every
/// provider's saved selection. A selection row that cannot be read is an
/// error, never every provider on Auto.
pub fn provider_accounts_revision(
    dir: &StateDir,
    file: Option<&ProvidersFile>,
) -> Result<String, StorageError> {
    Ok(revision_of(
        file,
        &try_read_provider_account_selections(dir)?,
    ))
}

fn revision_of(
    file: Option<&ProvidersFile>,
    selections: &BTreeMap<String, SavedSelection>,
) -> String {
    let mut hasher = Sha256::new();
    if let Some(FileRevision::Present(digest)) = file.and_then(ProvidersFile::revision) {
        hasher.update(digest);
    }
    for (provider, selection) in selections {
        hasher.update(REVISION_SEPARATOR);
        hasher.update(provider);
        hasher.update(REVISION_SEPARATOR);
        hasher.update(selection.to_string());
    }
    hasher
        .finalize()
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// What a [`change_pool`] left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolChanged {
    pub revision: String,
    /// `--account` or `CAUDRA_ACCOUNT` chooses for this process, so a saved
    /// selection holds here only once it runs without them.
    pub overridden: bool,
}

/// Makes `change` to `provider`'s provider accounts in one write of `providers.toml`,
/// then saves the selection. With `expected`, refuses unless the provider accounts
/// are still at that [`provider_accounts_revision`]. A selection that fails to save
/// puts the file back as it was, so the change lands whole or not at all.
pub fn change_pool(
    dir: &StateDir,
    provider: &str,
    expected: Option<&str>,
    locking: Locking,
    change: &PoolChange,
) -> Result<PoolChanged, PoolChangeError> {
    change_pool_with(dir, provider, expected, locking, change, |selection| {
        persist_saved_selection(dir, provider, selection)
    })
}

fn change_pool_with(
    dir: &StateDir,
    provider: &str,
    expected: Option<&str>,
    locking: Locking,
    change: &PoolChange,
    save_selection: impl FnOnce(&SavedSelection) -> Result<(), StorageError>,
) -> Result<PoolChanged, PoolChangeError> {
    let _edits = lock_provider_account_edits(dir)?;
    let mut file = ProvidersFile::load()?;
    check_revision(dir, &file, expected)?;
    if !listed_providers().iter().any(|listed| listed == provider) {
        return Err(PoolChangeError::UnknownProvider(provider.to_owned()));
    }
    let pool = pool_status(provider, None)?;
    let saved = try_read_provider_account_selections(dir)?
        .remove(provider)
        .unwrap_or_default();
    change.check(&pool, &saved)?;
    let earlier = file.clone();
    let flags = !change.fallback.is_empty() || !change.lend_only.is_empty();
    let edits_file = change.switching() || change.order.is_some() || flags;
    if change.order.is_some() || flags {
        list_saved_provider_accounts(&mut file, &pool)?;
    }
    if let Some(order) = &change.order {
        for (index, name) in order.iter().enumerate() {
            let at = file
                .get(provider)
                .and_then(|definition| {
                    definition
                        .accounts
                        .iter()
                        .position(|provider_account| &provider_account.name == name)
                })
                .unwrap_or(index);
            file.move_provider_account(provider, name, offset(at, index));
        }
    }
    for (name, fallback) in &change.fallback {
        edit_entry(&mut file, provider, name, |entry| {
            entry.fallback = *fallback
        })?;
    }
    for (name, lend_only) in &change.lend_only {
        edit_entry(&mut file, provider, name, |entry| {
            entry.lend_only = *lend_only
        })?;
    }
    if change.switching() {
        edit_switching_in(&mut file, provider, |switching| {
            if let Some(strategy) = change.strategy {
                switching.strategy = strategy;
            }
            if let Some(switch_below) = change.switch_below {
                switching.switch_below = switch_below;
            }
            if let Some(prefer_below) = change.prefer_below {
                switching.prefer_below = prefer_below;
            }
            if let Some(windows) = &change.windows {
                switching.windows.clone_from(windows);
            }
        })?;
    }
    if edits_file {
        file.save_with(locking)?;
    }
    let saved = change.selection.as_ref().map_or(Ok(()), save_selection);
    invalidate(Some(provider));
    if let Err(failed) = saved {
        if !edits_file {
            return Err(failed.into());
        }
        return match file.restore_with(&earlier, locking) {
            Ok(()) => Err(failed.into()),
            Err(restore) => {
                error!(%provider, kind = restore.kind(), "providers.toml kept a change whose selection failed");
                Err(PoolChangeError::PartlySaved(failed))
            }
        };
    }
    Ok(PoolChanged {
        revision: provider_accounts_revision(dir, Some(&file))?,
        overridden: pool.overridden,
    })
}

/// Changes `provider`'s `providers.toml` entry for `name`, when it has one.
fn edit_entry(
    file: &mut ProvidersFile,
    provider: &str,
    name: &str,
    edit: impl FnOnce(&mut ProviderAccountDef),
) -> Result<(), ProvidersFileError> {
    let Some(mut entry) = file
        .get(provider)
        .and_then(|definition| {
            definition
                .accounts
                .iter()
                .find(|provider_account| provider_account.name == name)
        })
        .cloned()
    else {
        return Ok(());
    };
    edit(&mut entry);
    file.upsert_provider_account(provider, &entry)
}

fn check_revision(
    dir: &StateDir,
    file: &ProvidersFile,
    expected: Option<&str>,
) -> Result<(), PoolChangeError> {
    match expected {
        Some(expected) if provider_accounts_revision(dir, Some(file))? != expected => {
            Err(PoolChangeError::Stale)
        }
        _ => Ok(()),
    }
}

/// [`set_provider_order`] while the provider accounts are still at `expected`.
/// Answers the revision after. One provider alone is refused, where
/// [`set_provider_order`] takes it for none.
pub fn change_provider_order(
    dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    providers: &[String],
) -> Result<String, PoolChangeError> {
    if (1..MIN_PROVIDER_ORDER).contains(&providers.len()) {
        return Err(PoolChangeError::TooFewProviders);
    }
    let _edits = lock_provider_account_edits(dir)?;
    let mut file = ProvidersFile::load()?;
    check_revision(dir, &file, expected)?;
    let listed = listed_providers();
    if let Some(unknown) = providers.iter().find(|provider| !listed.contains(provider)) {
        return Err(PoolChangeError::UnknownProvider(unknown.clone()));
    }
    file.set_provider_order(providers)?;
    file.save_with(locking)?;
    invalidate(None);
    Ok(provider_accounts_revision(dir, Some(&file))?)
}

/// Every provider's provider accounts as a remote editor reads them, at one revision.
#[derive(Debug, Clone)]
pub struct EditableProviderAccounts {
    /// Read before the rest, so a change made while they were read leaves
    /// it stale rather than naming values it never saw.
    pub revision: String,
    pub pools: Vec<PoolStatus>,
    /// Each provider's saved selection, which `--account` or
    /// `CAUDRA_ACCOUNT` may override in this process.
    pub stored: BTreeMap<String, SavedSelection>,
    /// The providers Auto moves a conversation across, first to last.
    pub across: Vec<String>,
}

/// Reads [`EditableProviderAccounts`] while no provider account edit can run, and fails when
/// the saved selections cannot be read.
pub fn editable_provider_accounts(
    dir: &StateDir,
) -> Result<EditableProviderAccounts, PoolChangeError> {
    let _edits = lock_provider_account_edits(dir)?;
    let stored = try_read_provider_account_selections(dir)?;
    let revision = revision_of(ProvidersFile::load().ok().as_ref(), &stored);
    let pools = listed_providers()
        .into_iter()
        .filter_map(|provider| match pool_status(&provider, None) {
            Ok(pool) => Some(pool),
            Err(error) => {
                warn!(%provider, kind = error.kind(), status = error.status(), "provider left out of the provider accounts list");
                None
            }
        })
        .collect();
    Ok(EditableProviderAccounts {
        revision,
        pools,
        stored,
        across: ProvidersConfig::load().provider_order().to_vec(),
    })
}

fn offset(from: usize, to: usize) -> isize {
    isize::try_from(to).unwrap_or(isize::MAX) - isize::try_from(from).unwrap_or(isize::MAX)
}

/// What signing out of a provider account undid besides its credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedOut {
    /// A credential was stored for it.
    pub had_credential: bool,
    /// It was the pinned provider account, so the provider is back on Auto.
    pub unpinned: bool,
}

/// What else on this machine names a provider account or a custom provider
/// by its name: the lending a hub keeps, which `caudra-serve` owns. Told of
/// each rename once its stored accounts moved.
pub trait RenameFollower: Send + Sync {
    /// Drops whatever still names `name`, which no provider account goes
    /// by, before a rename gives the name to another one, so nothing kept
    /// for an account of that name before reaches the renamed one.
    fn release(
        &self,
        dir: &StateDir,
        provider: &str,
        name: &ProviderAccountName,
    ) -> Result<(), Box<dyn StdError + Send + Sync>>;

    fn follow(
        &self,
        dir: &StateDir,
        provider: &str,
        from: &ProviderAccountName,
        to: &ProviderAccountName,
    ) -> Result<(), Box<dyn StdError + Send + Sync>>;

    /// Moves whatever names the custom provider `from`, renamed to `to`. A
    /// second call for the same rename moves nothing.
    fn follow_provider(
        &self,
        _dir: &StateDir,
        _from: &str,
        _to: &str,
    ) -> Result<(), Box<dyn StdError + Send + Sync>> {
        Ok(())
    }

    /// Drops whatever still names the provider `slug`, which no provider
    /// is defined by, before a rename gives the slug to another one, so
    /// nothing kept for a provider of that slug before reaches the renamed
    /// one.
    fn release_provider(
        &self,
        _dir: &StateDir,
        _slug: &str,
    ) -> Result<(), Box<dyn StdError + Send + Sync>> {
        Ok(())
    }
}

static RENAME_FOLLOWER: RwLock<Option<Arc<dyn RenameFollower>>> = RwLock::new(None);

/// Makes `follower` follow every rename this process makes, in place of any
/// installed before.
pub fn install_rename_follower(follower: Arc<dyn RenameFollower>) {
    *RENAME_FOLLOWER
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(follower);
}

pub(crate) fn rename_follower() -> Option<Arc<dyn RenameFollower>> {
    RENAME_FOLLOWER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Renames `from` everywhere this machine names it, with `expected` while
/// the provider accounts are still at that [`provider_accounts_revision`].
/// `to` is refused while any provider account goes by it, but for an entry
/// `providers.toml` lists signed out, which a stored provider account with
/// no entry of its own fills. Answers the revision after.
///
/// What a hub still keeps under `to` for an account gone by that name is
/// dropped first. A [`PendingRename`] on disk comes next, then the stored record, the
/// `providers.toml` entry, the history the state database keeps, the pin,
/// this process's conversations and `--account`, what a hub lends, and the
/// history once more for turns that finished under the old name meanwhile;
/// the pending record goes last. The account exists under `to` before
/// anything names it there, and each step does nothing a second time, so the
/// next rename finishes one a failure or a crash stopped, before its own; the
/// same rename again finishes it at any revision. Every other process follows
/// at its next request.
pub fn rename_provider_account(
    dir: &StateDir,
    provider: &str,
    expected: Option<&str>,
    locking: Locking,
    from: &ProviderAccountName,
    to: &ProviderAccountName,
) -> Result<String, PoolChangeError> {
    rename_provider_account_with(
        dir,
        provider,
        expected,
        locking,
        from,
        to,
        rename_account_history,
    )
}

type MoveHistory = fn(&StateDir, &str, &str, &str) -> Result<HistoryMoved, StorageError>;

fn rename_provider_account_with(
    dir: &StateDir,
    provider: &str,
    expected: Option<&str>,
    locking: Locking,
    from: &ProviderAccountName,
    to: &ProviderAccountName,
    move_history: MoveHistory,
) -> Result<String, PoolChangeError> {
    let _edits = lock_provider_account_edits(dir)?;
    let mut file = ProvidersFile::load()?;
    let requested = PendingRename {
        provider: provider.to_owned(),
        from: from.clone(),
        to: to.clone(),
    };
    let pending = pending_provider_account_rename(dir)?;
    if pending.as_ref() != Some(&requested) {
        check_revision(dir, &file, expected)?;
    }
    if let Some(pending) = pending {
        finish_rename(dir, &mut file, locking, &pending, move_history)?;
        if pending == requested {
            return Ok(provider_accounts_revision(dir, Some(&file))?);
        }
    }
    let configured = listed(&file, provider, from);
    if !configured && !stored(dir, provider, from)? {
        return Err(PoolChangeError::UnknownProviderAccount {
            provider: provider.to_owned(),
            name: from.to_string(),
        });
    }
    if from == to
        || stored(dir, provider, to)?
        || (configured && listed(&file, provider, to))
        || signed_in_as(provider, to)
    {
        return Err(PoolChangeError::ProviderAccountExists {
            provider: provider.to_owned(),
            name: to.to_string(),
        });
    }
    if let Some(follower) = rename_follower() {
        follower.release(dir, provider, to).map_err(|reason| {
            PoolChangeError::LendingUnreleased {
                provider: provider.to_owned(),
                name: to.to_string(),
                reason: reason.to_string(),
            }
        })?;
    }
    begin_provider_account_rename(dir, &requested)?;
    finish_rename(dir, &mut file, locking, &requested, move_history)?;
    Ok(provider_accounts_revision(dir, Some(&file))?)
}

/// Finishes a rename of one of `provider`'s accounts that a crash stopped,
/// unless another change holds the provider accounts now, as a rename still
/// under way does.
pub(crate) fn finish_stopped_rename(dir: &StateDir, provider: &str) {
    let stopped = || {
        pending_provider_account_rename(dir)
            .ok()
            .flatten()
            .filter(|pending| pending.provider == provider)
    };
    if stopped().is_none() {
        return;
    }
    let _edits = match try_lock_provider_account_edits(dir) {
        Ok(Some(edits)) => edits,
        Ok(None) => return,
        Err(error) => {
            warn!(%provider, %error, "could not finish a provider account rename that stopped");
            return;
        }
    };
    let Some(pending) = stopped() else {
        return;
    };
    let finished = ProvidersFile::load()
        .map_err(PoolChangeError::from)
        .and_then(|mut file| {
            finish_rename(
                dir,
                &mut file,
                Locking::BestEffort,
                &pending,
                rename_account_history,
            )
        });
    if let Err(error) = finished {
        warn!(%provider, from = %pending.from, to = %pending.to, %error, "could not finish a provider account rename that stopped");
    }
}

fn listed(file: &ProvidersFile, provider: &str, name: &ProviderAccountName) -> bool {
    file.get(provider).is_some_and(|definition| {
        definition
            .accounts
            .iter()
            .any(|provider_account| provider_account.name == name.as_str())
    })
}

fn stored(
    dir: &StateDir,
    provider: &str,
    name: &ProviderAccountName,
) -> Result<bool, StorageError> {
    load_provider_account(dir, &ProviderAccountId::new(provider, name.clone()))
        .map(|record| record.is_some())
}

/// Runs every step of `rename` [`begin_provider_account_rename`] recorded
/// that is not done yet. The stored record moves first, so while it has not
/// moved nothing else has: a failure there, or a login that took `to`
/// meanwhile, drops the pending record and refuses as if nothing began.
/// Any later failure keeps it and answers [`PoolChangeError::PartlyRenamed`].
fn finish_rename(
    dir: &StateDir,
    file: &mut ProvidersFile,
    locking: Locking,
    rename: &PendingRename,
    move_history: MoveHistory,
) -> Result<(), PoolChangeError> {
    let PendingRename { provider, from, to } = rename;
    let partly = |source: PoolChangeError| PoolChangeError::PartlyRenamed {
        provider: provider.clone(),
        from: from.to_string(),
        to: to.to_string(),
        source: Box::new(source),
    };
    let saved = stored(dir, provider, from).map_err(|error| partly(error.into()))?;
    if saved {
        let moved =
            caudra_storage::provider_accounts::rename_provider_account(dir, provider, from, to)
                .map_err(|error| match error {
                    StorageError::ProviderAccountExists(_) => {
                        PoolChangeError::ProviderAccountExists {
                            provider: provider.clone(),
                            name: to.to_string(),
                        }
                    }
                    error => error.into(),
                });
        if let Err(refused) = moved {
            end_provider_account_rename(dir).map_err(|error| partly(error.into()))?;
            return Err(refused);
        }
    }
    let configured = listed(file, provider, from);
    let rest = (|| -> Result<(HistoryMoved, bool), PoolChangeError> {
        if configured {
            file.rename_provider_account(provider, from.as_str(), to.as_str())?;
            file.save_with(locking)?;
        }
        let moved = move_history(dir, provider, from.as_str(), to.as_str())?;
        let repinned = read_provider_account_selection(dir, provider)
            == ProviderAccountSelection::Pinned(from.clone());
        if repinned {
            persist_provider_account_selection(
                dir,
                provider,
                &ProviderAccountSelection::Pinned(to.clone()),
            )?;
        }
        Ok((moved, repinned))
    })();
    follow_rename(provider, from, to);
    invalidate(Some(provider));
    let (moved, repinned) = rest.map_err(partly)?;
    let lending = rename_follower().map(|follower| follower.follow(dir, provider, from, to));
    let late = move_history(dir, provider, from.as_str(), to.as_str())
        .map_err(|error| partly(error.into()))?;
    end_provider_account_rename(dir).map_err(|error| partly(error.into()))?;
    info!(
        %provider,
        %from,
        %to,
        configured,
        stored = saved,
        repinned,
        health = moved.health + late.health,
        usage_buckets = moved.usage_buckets + late.usage_buckets,
        switches = moved.switches + late.switches,
        cache_warm_episodes = moved.cache_warm_episodes + late.cache_warm_episodes,
        limits = moved.limits + late.limits,
        "renamed a provider account"
    );
    if let Some(Err(reason)) = lending {
        return Err(PoolChangeError::LendingKept {
            provider: provider.clone(),
            from: from.to_string(),
            to: to.to_string(),
            reason: reason.to_string(),
        });
    }
    Ok(())
}

/// Whether `provider`'s pool, read again now, lists a provider account named
/// `name` that is more than an entry `providers.toml` lists signed out: a
/// key a variable or the file holds, or one a hub lends.
fn signed_in_as(provider: &str, name: &ProviderAccountName) -> bool {
    invalidate(Some(provider));
    pool_status(provider, None).is_ok_and(|pool| {
        pool.provider_accounts.iter().any(|provider_account| {
            provider_account.name == name.as_str()
                && provider_account.kind != ProviderAccountKind::SignedOut
        })
    })
}

/// Deletes the stored credential and quota readings of `name`, leaving any
/// `providers.toml` entry to list it as signed out. A pin on it falls back
/// to Auto, since requests could only fail while it stood.
pub fn sign_out(
    dir: &StateDir,
    provider: &str,
    name: &ProviderAccountName,
) -> Result<SignedOut, AgentError> {
    let _edits = lock_provider_account_edits(dir)?;
    sign_out_locked(dir, provider, name)
}

fn sign_out_locked(
    dir: &StateDir,
    provider: &str,
    name: &ProviderAccountName,
) -> Result<SignedOut, AgentError> {
    let had_credential =
        delete_provider_account(dir, &ProviderAccountId::new(provider, name.clone()))?;
    delete_provider_account_health(dir, provider, name.as_str())?;
    let unpinned = read_provider_account_selection(dir, provider)
        == ProviderAccountSelection::Pinned(name.clone());
    if unpinned {
        persist_provider_account_selection(dir, provider, &ProviderAccountSelection::Auto)?;
    }
    invalidate(Some(provider));
    Ok(SignedOut {
        had_credential,
        unpinned,
    })
}

/// [`sign_out`], and the `providers.toml` entry goes too.
pub fn forget_provider_account(
    dir: &StateDir,
    provider: &str,
    name: &ProviderAccountName,
) -> Result<SignedOut, AgentError> {
    let _edits = lock_provider_account_edits(dir)?;
    let mut file = ProvidersFile::load().map_err(config_error)?;
    if file.remove_provider_account(provider, name.as_str()) {
        file.save().map_err(config_error)?;
    }
    sign_out_locked(dir, provider, name)
}

/// Moves `name` by `offset` places in the order Auto tries the provider accounts,
/// towards the front when negative. That order lives in `providers.toml`, so
/// the saved provider accounts it does not list yet join it first, in the order they
/// are tried now. False when the provider account was already at that end.
pub fn move_provider_account(
    dir: &StateDir,
    provider: &str,
    name: &ProviderAccountName,
    offset: isize,
) -> Result<bool, AgentError> {
    let _edits = lock_provider_account_edits(dir)?;
    let pool = pool_status(provider, None)?;
    let provider_account = pool
        .provider_accounts
        .iter()
        .find(|provider_account| provider_account.name == name.as_str())
        .ok_or_else(|| missing(provider, name))?;
    if !orderable(provider_account) {
        return Err(AgentError::Config {
            message: format!(
                "{provider} account `{name}` is not a saved account, so it is always tried after them"
            ),
        });
    }
    let mut file = ProvidersFile::load().map_err(config_error)?;
    list_saved_provider_accounts(&mut file, &pool).map_err(config_error)?;
    let moved = file.move_provider_account(provider, name.as_str(), offset);
    if moved {
        file.save().map_err(config_error)?;
        invalidate(Some(provider));
    }
    Ok(moved)
}

/// Keeps the thresholds and windows `[SLUG.switching]` already sets.
pub fn set_strategy(
    dir: &StateDir,
    provider: &str,
    strategy: SwitchStrategy,
) -> Result<(), AgentError> {
    edit_switching(dir, provider, |switching| switching.strategy = strategy)
}

/// Keeps the strategy and windows `[SLUG.switching]` already sets.
pub fn set_thresholds(
    dir: &StateDir,
    provider: &str,
    switch_below: u8,
    prefer_below: u8,
) -> Result<(), AgentError> {
    edit_switching(dir, provider, |switching| {
        switching.switch_below = switch_below;
        switching.prefer_below = prefer_below;
    })
}

fn edit_switching(
    dir: &StateDir,
    provider: &str,
    edit: impl FnOnce(&mut SwitchingDef),
) -> Result<(), AgentError> {
    let _edits = lock_provider_account_edits(dir)?;
    let mut file = ProvidersFile::load().map_err(config_error)?;
    edit_switching_in(&mut file, provider, edit)
        .and_then(|()| file.save())
        .map_err(config_error)?;
    invalidate(Some(provider));
    Ok(())
}

fn edit_switching_in(
    file: &mut ProvidersFile,
    provider: &str,
    edit: impl FnOnce(&mut SwitchingDef),
) -> Result<(), ProvidersFileError> {
    let mut switching = file
        .get(provider)
        .and_then(|definition| definition.switching.clone())
        .unwrap_or_default();
    edit(&mut switching);
    file.set_switching(provider, &switching)
}

/// The providers Auto moves a conversation across, first to last. Fewer
/// than two drops the order, which keeps every conversation on its provider.
pub fn set_provider_order(dir: &StateDir, providers: &[String]) -> Result<(), AgentError> {
    let _edits = lock_provider_account_edits(dir)?;
    let mut file = ProvidersFile::load().map_err(config_error)?;
    file.set_provider_order(kept_order(providers))
        .and_then(|()| file.save())
        .map_err(config_error)
}

fn kept_order(providers: &[String]) -> &[String] {
    match providers.len() < MIN_PROVIDER_ORDER {
        true => &[],
        false => providers,
    }
}

/// Adds an entry for each saved provider account `providers.toml` does not list yet,
/// in the order they are tried now, so a move or a `fallback` changes
/// nothing else about the order.
fn list_saved_provider_accounts(
    file: &mut ProvidersFile,
    pool: &PoolStatus,
) -> Result<(), ProvidersFileError> {
    for provider_account in pool
        .provider_accounts
        .iter()
        .filter(|provider_account| orderable(provider_account) && !provider_account.configured)
    {
        let entry = ProviderAccountDef {
            name: provider_account.name.clone(),
            api_key: None,
            fallback: false,
            lend_only: false,
        };
        file.upsert_provider_account(&pool.provider, &entry)?;
    }
    Ok(())
}

/// What a pin may name: a provider account signed in here whose login has not
/// ended, or a hub's that its hub lends now. `/providers` signs in to any
/// other instead.
pub fn pinnable(provider_account: &ProviderAccountStatus) -> bool {
    !provider_account.login_ended()
        && !matches!(
            provider_account.kind,
            ProviderAccountKind::SignedOut | ProviderAccountKind::HubUnreachable
        )
}

/// What `providers.toml` can list: its own entries and the credentials
/// `caudra auth login` saved, not the provider key or its variable. A hub's
/// provider accounts are always tried after them.
pub fn orderable(provider_account: &ProviderAccountStatus) -> bool {
    provider_account.hub_provider_account.is_none()
        && (provider_account.configured
            || matches!(
                provider_account.kind,
                ProviderAccountKind::Subscription | ProviderAccountKind::StoredKey
            ))
}

/// A provider account `caudra auth login` saved here, the only kind that can be
/// made lend only. A key read from a variable or `providers.toml` stays usable.
pub fn takes_lend_only(provider_account: &ProviderAccountStatus) -> bool {
    provider_account.hub_provider_account.is_none()
        && matches!(
            provider_account.kind,
            ProviderAccountKind::Subscription | ProviderAccountKind::StoredKey
        )
}

/// A saved pay-per-token key, whose `fallback` lets Auto move a
/// subscription conversation onto it.
pub fn takes_fallback(provider_account: &ProviderAccountStatus) -> bool {
    orderable(provider_account)
        && matches!(
            provider_account.kind,
            ProviderAccountKind::StoredKey
                | ProviderAccountKind::EnvKey
                | ProviderAccountKind::ConfigKey
        )
}

fn missing(provider: &str, name: &ProviderAccountName) -> AgentError {
    AgentError::Config {
        message: format!("{provider} has no account named `{name}`"),
    }
}

fn config_error(error: ProvidersFileError) -> AgentError {
    AgentError::Config {
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::provider_accounts::AccountIdentity;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::model::Billing;
    use crate::provider_accounts::route::ProviderAccountTier;

    const PROVIDER: &str = "anthropic";
    const WORK: &str = "work";
    const PERSONAL: &str = "personal";
    const SPARE_KEY: &str = "spare";
    const ENV_KEY: &str = "env-1";
    const LENT: &str = "team-hub";
    const STALE: &str = "0";
    const GONE: &str = "gone";
    const AWAY: &str = "away-hub";
    const HUB: &str = "hub-fingerprint";
    const AUTO: &str = "auto";

    fn provider_account(name: &str, kind: ProviderAccountKind) -> ProviderAccountStatus {
        ProviderAccountStatus {
            name: name.to_owned(),
            hub_provider_account: None,
            hub: None,
            kind,
            billing: Billing::Subscription,
            fallback: false,
            lend_only: false,
            configured: false,
            identity: AccountIdentity::default(),
            login_ends_at: None,
            masked_key: None,
            env_var: None,
            windows: Vec::new(),
            observed_at: 0,
            read_at: 0,
            blocked_until: None,
            tier: ProviderAccountTier::Healthy,
            left_percent: None,
            tightest_window: None,
        }
    }

    fn pool() -> PoolStatus {
        PoolStatus {
            provider: PROVIDER.to_owned(),
            selection: ProviderAccountSelection::Auto,
            overridden: false,
            strategy: SwitchStrategy::default(),
            switch_below: 5,
            prefer_below: 20,
            windows: None,
            provider_accounts: vec![
                provider_account(WORK, ProviderAccountKind::Subscription),
                provider_account(PERSONAL, ProviderAccountKind::Subscription),
                provider_account(SPARE_KEY, ProviderAccountKind::StoredKey),
                provider_account(ENV_KEY, ProviderAccountKind::EnvKey),
                ProviderAccountStatus {
                    hub_provider_account: Some(WORK.to_owned()),
                    hub: Some(HUB.to_owned()),
                    ..provider_account(LENT, ProviderAccountKind::HubSubscription)
                },
                ProviderAccountStatus {
                    hub_provider_account: Some(AWAY.to_owned()),
                    hub: Some(HUB.to_owned()),
                    ..provider_account(AWAY, ProviderAccountKind::HubUnreachable)
                },
                ProviderAccountStatus {
                    configured: true,
                    ..provider_account(GONE, ProviderAccountKind::SignedOut)
                },
            ],
            next: None,
        }
    }

    fn order(names: &[&str]) -> PoolChange {
        PoolChange {
            order: Some(names.iter().map(|name| (*name).to_owned()).collect()),
            ..PoolChange::default()
        }
    }

    #[test]
    fn every_saved_provider_account_once_is_an_order() {
        assert!(
            order(&[GONE, SPARE_KEY, PERSONAL, WORK])
                .check(&pool(), &SavedSelection::default())
                .is_ok()
        );
    }

    #[test_case(&[LENT, WORK, PERSONAL, SPARE_KEY, GONE], "HubProviderAccount" ; "a_hub_provider_account")]
    #[test_case(&[ENV_KEY, WORK, PERSONAL, SPARE_KEY, GONE], "NotOrderable" ; "an_environment_key")]
    #[test_case(&[WORK, WORK, PERSONAL, SPARE_KEY, GONE], "Repeated" ; "a_repeat")]
    #[test_case(&[WORK, PERSONAL, SPARE_KEY], "Stale" ; "one_left_out")]
    #[test_case(&["nobody", WORK, PERSONAL, SPARE_KEY, GONE], "UnknownProviderAccount" ; "an_unknown_name")]
    fn an_order_lists_only_this_machines_saved_provider_accounts(names: &[&str], refusal: &str) {
        let refused = order(names)
            .check(&pool(), &SavedSelection::default())
            .unwrap_err();

        assert!(format!("{refused:?}").starts_with(refusal), "{refused:?}");
    }

    /// A hub's provider account is pinned by its hub and the hub's own name, never
    /// by the name the pool shows for it.
    #[test_case(GONE, Some("SignedOut") ; "signed_out")]
    #[test_case("hub:hub-fingerprint/away-hub", Some("Unreachable") ; "a_hub_provider_account_its_hub_does_not_lend_now")]
    #[test_case("hub:hub-fingerprint/work", None ; "a_hub_provider_account")]
    #[test_case(LENT, Some("UnknownProviderAccount") ; "a_hub_provider_account_by_the_pools_name")]
    #[test_case(ENV_KEY, None ; "an_environment_key")]
    fn a_pin_needs_a_provider_account_signed_in(pin: &str, refusal: Option<&str>) {
        let change = PoolChange {
            selection: Some(pin.parse().unwrap()),
            ..PoolChange::default()
        };

        let refused = change
            .check(&pool(), &SavedSelection::default())
            .err()
            .map(|error| format!("{error:?}"));

        assert_eq!(
            refused
                .as_deref()
                .map(|error| error.split([' ', '{']).next().unwrap()),
            refusal
        );
    }

    /// The pool's own thresholds are 5 and 20, which a change of one keeps
    /// for the other.
    #[test_case(Some(20), Some(10), false ; "crossed")]
    #[test_case(Some(0), Some(1), true ; "drain_completely")]
    #[test_case(None, Some(101), false ; "past_a_hundred")]
    #[test_case(Some(20), None, false ; "at_the_kept_prefer_below")]
    #[test_case(Some(19), None, true ; "under_the_kept_prefer_below")]
    fn thresholds_stay_in_order(
        switch_below: Option<u8>,
        prefer_below: Option<u8>,
        accepted: bool,
    ) {
        let change = PoolChange {
            switch_below,
            prefer_below,
            ..PoolChange::default()
        };

        assert_eq!(
            change.check(&pool(), &SavedSelection::default()).is_ok(),
            accepted
        );
    }

    #[test_case(SPARE_KEY, true ; "a_saved_key")]
    #[test_case(WORK, false ; "a_subscription")]
    #[test_case(ENV_KEY, false ; "a_key_no_entry_names")]
    fn fallback_takes_a_saved_key(name: &str, accepted: bool) {
        let change = PoolChange {
            fallback: BTreeMap::from([(name.to_owned(), true)]),
            ..PoolChange::default()
        };

        assert_eq!(
            change.check(&pool(), &SavedSelection::default()).is_ok(),
            accepted
        );
    }

    #[test_case(WORK, false, None ; "a_subscription")]
    #[test_case(SPARE_KEY, false, None ; "a_saved_key")]
    #[test_case(GONE, false, Some("NotSaved") ; "a_signed_out_entry")]
    #[test_case(ENV_KEY, false, Some("NotSaved") ; "a_key_no_entry_names")]
    #[test_case(ENV_KEY, true, Some("NotSaved") ; "an_entry_that_reads_a_variable")]
    #[test_case(LENT, false, Some("NotSaved") ; "a_hub_provider_account")]
    fn lend_only_takes_a_provider_account_login_saved(
        name: &str,
        configured: bool,
        refusal: Option<&str>,
    ) {
        let mut pool = pool();
        for provider_account in pool
            .provider_accounts
            .iter_mut()
            .filter(|provider_account| provider_account.name == name)
        {
            provider_account.configured |= configured;
        }
        let change = PoolChange {
            lend_only: BTreeMap::from([(name.to_owned(), true)]),
            ..PoolChange::default()
        };

        assert_eq!(
            refusal_of(change.check(&pool, &SavedSelection::default())).as_deref(),
            refusal
        );
    }

    #[test_case(GONE ; "a_signed_out_entry")]
    #[test_case(SPARE_KEY ; "a_saved_key")]
    fn lend_only_is_cleared_on_any_entry(name: &str) {
        let change = PoolChange {
            lend_only: BTreeMap::from([(name.to_owned(), false)]),
            ..PoolChange::default()
        };

        assert_eq!(
            refusal_of(change.check(&pool(), &SavedSelection::default())),
            None
        );
    }

    /// `effective` is what `--account` or `CAUDRA_ACCOUNT` holds this
    /// process to, apart from the `saved` selection every other process uses.
    #[test_case(PoolChange::default(), WORK, WORK, Some("PinnedLendOnly") ; "kept")]
    #[test_case(PoolChange { selection: Some(SavedSelection::default()), ..PoolChange::default() }, WORK, WORK, None ; "moved_to_auto_in_the_same_change")]
    #[test_case(PoolChange::default(), WORK, AUTO, Some("PinnedLendOnly") ; "saved_while_this_process_runs_on_auto")]
    #[test_case(PoolChange::default(), AUTO, WORK, None ; "pinned_only_in_this_process")]
    fn a_saved_pin_is_not_made_lend_only(
        change: PoolChange,
        saved: &str,
        effective: &str,
        refusal: Option<&str>,
    ) {
        let pool = PoolStatus {
            selection: effective.parse().unwrap(),
            overridden: saved != effective,
            ..pool()
        };
        let change = PoolChange {
            lend_only: BTreeMap::from([(WORK.to_owned(), true)]),
            ..change
        };

        assert_eq!(
            refusal_of(change.check(&pool, &saved.parse().unwrap())).as_deref(),
            refusal
        );
    }

    #[test_case(BTreeMap::new(), Some("LendOnly") ; "lend_only")]
    #[test_case(BTreeMap::from([(WORK.to_owned(), false)]), None ; "used_here_again_in_the_same_change")]
    fn a_lend_only_provider_account_is_not_pinned(
        lend_only: BTreeMap<String, bool>,
        refusal: Option<&str>,
    ) {
        let mut pool = pool();
        pool.provider_accounts[0].lend_only = true;
        let change = PoolChange {
            selection: Some(WORK.parse().unwrap()),
            lend_only,
            ..PoolChange::default()
        };

        assert_eq!(
            refusal_of(change.check(&pool, &SavedSelection::default())).as_deref(),
            refusal
        );
    }

    fn refusal_of(checked: Result<(), PoolChangeError>) -> Option<String> {
        checked.err().map(|error| {
            format!("{error:?}")
                .split([' ', '{'])
                .next()
                .unwrap()
                .to_owned()
        })
    }

    /// A pin, a hub pin and Auto each move the revision, so a write made
    /// against the page's read of the selection fails once it changed.
    #[test]
    fn the_revision_follows_the_selection() {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let revision = || provider_accounts_revision(&dir, None).unwrap();
        let auto = revision();
        let pinned = ProviderAccountSelection::Pinned(ProviderAccountName::new(WORK).unwrap());

        persist_provider_account_selection(&dir, PROVIDER, &pinned).unwrap();
        let pinned_revision = revision();
        let hub_pin = SavedSelection::Hub {
            hub: HUB.to_owned(),
            provider_account: ProviderAccountName::new(WORK).unwrap(),
        };
        persist_saved_selection(&dir, PROVIDER, &hub_pin).unwrap();
        let hub_revision = revision();
        persist_provider_account_selection(&dir, PROVIDER, &ProviderAccountSelection::Auto)
            .unwrap();

        assert_ne!(auto, pinned_revision);
        assert_ne!(pinned_revision, hub_revision);
        assert_eq!(revision(), auto);
    }

    #[test_case(&[PROVIDER], false ; "one_provider")]
    #[test_case(&[], true ; "none_clears_it")]
    fn a_provider_order_of_one_is_refused(providers: &[&str], accepted: bool) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let providers: Vec<String> = providers
            .iter()
            .map(|provider| (*provider).to_owned())
            .collect();

        let refused = change_provider_order(&dir, Some(STALE), Locking::BestEffort, &providers);

        let expected = match accepted {
            true => "Stale",
            false => "TooFewProviders",
        };
        assert_eq!(format!("{:?}", refused.unwrap_err()), expected);
    }

    /// `providers.toml` lives in the config directory the whole test run
    /// shares, so these run in a child of the test binary with one of its
    /// own.
    #[cfg(target_os = "linux")]
    mod own_config {
        use std::env;
        use std::fs;
        use std::path::PathBuf;
        use std::process::Command;
        use std::sync::Mutex;
        use std::thread;

        use caudra_config::api_key::ApiKeySetting;
        use caudra_storage::auth::ProviderCredentials;
        use caudra_storage::paths;
        use caudra_storage::provider_accounts::{
            StoredProviderAccount, StoredProviderAccountHealth, StoredSecret,
            load_provider_account_health, save_provider_account, save_provider_account_health,
        };

        use super::*;
        use crate::provider_accounts::registry::select_provider_account;

        const CHILD_ENV: &str = "CAUDRA_TEST_MANAGE_PROVIDER_ACCOUNTS";
        const KEY_ENV: &str = "CAUDRA_TEST_MANAGE_PROVIDER_ACCOUNTS_KEY";
        const PROVIDER_KEY_ENV: &str = "ANTHROPIC_API_KEY";
        const KEY: &str = "sk-ant-test";
        const TESTS: &str = "provider_accounts::manage::tests::own_config::";
        const FILE: &str = "providers.toml";
        const RENAMED: &str = "team";
        const SAVED: &str = "saved";
        const NOBODY: &str = "nobody";
        /// What the child's test harness prints once it ran the one test it
        /// names, which a misspelt name would not.
        const RAN_ONE: &str = "1 passed";

        /// Runs `body` in a child of this test binary whose config
        /// directory holds `providers.toml` with two provider accounts, [`WORK`] and
        /// [`PERSONAL`], over a state directory of its own.
        fn in_own_config(test: &str, body: impl FnOnce(&StateDir)) {
            let Some(root) = env::var_os(CHILD_ENV) else {
                let root = TempDir::new().unwrap();
                let output = Command::new(env::current_exe().unwrap())
                    .args(["--exact", &format!("{TESTS}{test}"), "--nocapture"])
                    .env(CHILD_ENV, root.path())
                    .env("HOME", root.path())
                    .env("XDG_CONFIG_HOME", root.path().join("config"))
                    .env(KEY_ENV, KEY)
                    .env_remove(PROVIDER_KEY_ENV)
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
            let mut file = ProvidersFile::load().unwrap();
            for name in [WORK, PERSONAL] {
                let entry = ProviderAccountDef {
                    name: name.to_owned(),
                    api_key: Some(ApiKeySetting::env(KEY_ENV)),
                    fallback: false,
                    lend_only: false,
                };
                file.upsert_provider_account(PROVIDER, &entry).unwrap();
            }
            file.save().unwrap();
            body(&StateDir::from_path(PathBuf::from(root).join("state")));
        }

        fn pin(name: &str) -> PoolChange {
            PoolChange {
                selection: Some(SavedSelection::Own(ProviderAccountSelection::Pinned(
                    ProviderAccountName::new(name).unwrap(),
                ))),
                ..PoolChange::default()
            }
        }

        fn revision(dir: &StateDir) -> String {
            provider_accounts_revision(dir, Some(&ProvidersFile::load().unwrap())).unwrap()
        }

        /// Two edits checked against one revision, each holding the lock
        /// apart as two processes would: one lands, the other is stale.
        #[test]
        fn two_edits_of_one_revision_land_one() {
            in_own_config("two_edits_of_one_revision_land_one", |dir| {
                let read = revision(dir);

                let outcomes: Vec<_> = thread::scope(|scope| {
                    [WORK, PERSONAL]
                        .map(|name| {
                            let read = &read;
                            scope.spawn(move || {
                                change_pool(
                                    dir,
                                    PROVIDER,
                                    Some(read),
                                    Locking::BestEffort,
                                    &pin(name),
                                )
                            })
                        })
                        .map(|edit| edit.join().unwrap())
                        .into_iter()
                        .collect()
                });

                let landed = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
                let stale = outcomes
                    .iter()
                    .filter(|outcome| matches!(outcome, Err(PoolChangeError::Stale)))
                    .count();
                assert_eq!((landed, stale), (1, 1), "{outcomes:?}");
            });
        }

        /// A selection that fails after `providers.toml` saved the rest of
        /// the change puts the file back, so the provider accounts stay at the
        /// revision the page read.
        #[test]
        fn a_failed_selection_puts_providers_toml_back() {
            in_own_config("a_failed_selection_puts_providers_toml_back", |dir| {
                let path = paths::config_dir().unwrap().join(FILE);
                let before = fs::read(&path).unwrap();
                let read = revision(dir);
                let change = PoolChange {
                    strategy: Some(SwitchStrategy::Ordered),
                    ..pin(WORK)
                };

                let failed = change_pool_with(
                    dir,
                    PROVIDER,
                    Some(&read),
                    Locking::BestEffort,
                    &change,
                    |_| Err(StorageError::ProviderAccountsBusy),
                );

                assert!(
                    matches!(failed, Err(PoolChangeError::Selection(_))),
                    "{failed:?}"
                );
                assert_eq!(fs::read(&path).unwrap(), before);
                assert_eq!(revision(dir), read);
            });
        }

        /// An entry `providers.toml` makes lend only stays listed with its
        /// flag, Auto and its preview pass it by, neither a change nor
        /// `caudra auth use` pins it, and a change clears it. A change never
        /// sets it on an entry that reads its key from a variable.
        #[test]
        fn a_lend_only_provider_account_is_kept_out_of_this_machines_choice() {
            in_own_config(
                "a_lend_only_provider_account_is_kept_out_of_this_machines_choice",
                |dir| {
                    let lend = |name: &str, lend_only: bool| PoolChange {
                        lend_only: BTreeMap::from([(name.to_owned(), lend_only)]),
                        ..PoolChange::default()
                    };
                    let mut file = ProvidersFile::load().unwrap();
                    let entry = file.get(PROVIDER).unwrap().accounts[0].clone();
                    file.upsert_provider_account(
                        PROVIDER,
                        &ProviderAccountDef {
                            lend_only: true,
                            ..entry
                        },
                    )
                    .unwrap();
                    file.save().unwrap();
                    invalidate(Some(PROVIDER));

                    let pool = pool_status(PROVIDER, None).unwrap();
                    let flags: Vec<_> = pool
                        .provider_accounts
                        .iter()
                        .map(|provider_account| {
                            (provider_account.name.as_str(), provider_account.lend_only)
                        })
                        .collect();
                    assert_eq!(flags, [(WORK, true), (PERSONAL, false)]);
                    assert_eq!(pool.next.map(|next| next.name).as_deref(), Some(PERSONAL));
                    assert!(matches!(
                        change_pool(dir, PROVIDER, None, Locking::BestEffort, &pin(WORK)),
                        Err(PoolChangeError::LendOnly { .. })
                    ));
                    let pinned =
                        ProviderAccountSelection::Pinned(ProviderAccountName::new(WORK).unwrap());
                    assert!(select_provider_account(dir, PROVIDER, &pinned).is_err());
                    assert!(matches!(
                        change_pool(
                            dir,
                            PROVIDER,
                            None,
                            Locking::BestEffort,
                            &lend(PERSONAL, true)
                        ),
                        Err(PoolChangeError::NotSaved { .. })
                    ));

                    change_pool(dir, PROVIDER, None, Locking::BestEffort, &lend(WORK, false))
                        .unwrap();
                    assert!(
                        pool_status(PROVIDER, None)
                            .unwrap()
                            .provider_accounts
                            .iter()
                            .all(|provider_account| !provider_account.lend_only)
                    );
                },
            );
        }

        /// What a hub's lending would hear of each rename.
        #[derive(Default)]
        struct Following {
            released: Mutex<Vec<String>>,
            followed: Mutex<Vec<(String, String, String)>>,
        }

        impl RenameFollower for Following {
            fn release(
                &self,
                _: &StateDir,
                _: &str,
                name: &ProviderAccountName,
            ) -> Result<(), Box<dyn StdError + Send + Sync>> {
                self.released.lock().unwrap().push(name.to_string());
                Ok(())
            }

            fn follow(
                &self,
                _: &StateDir,
                provider: &str,
                from: &ProviderAccountName,
                to: &ProviderAccountName,
            ) -> Result<(), Box<dyn StdError + Send + Sync>> {
                self.followed.lock().unwrap().push((
                    provider.to_owned(),
                    from.to_string(),
                    to.to_string(),
                ));
                Ok(())
            }
        }

        fn name(name: &str) -> ProviderAccountName {
            ProviderAccountName::new(name).unwrap()
        }

        fn rename(dir: &StateDir, from: &str, to: &str) -> Result<String, PoolChangeError> {
            rename_provider_account(
                dir,
                PROVIDER,
                None,
                Locking::BestEffort,
                &name(from),
                &name(to),
            )
        }

        fn save_key(dir: &StateDir, provider_account: &str) {
            save_provider_account(
                dir,
                &ProviderAccountId::new(PROVIDER, name(provider_account)),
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

        fn entries() -> Vec<String> {
            ProvidersFile::load()
                .unwrap()
                .get(PROVIDER)
                .map(|definition| {
                    definition
                        .accounts
                        .iter()
                        .map(|provider_account| provider_account.name.clone())
                        .collect()
                })
                .unwrap_or_default()
        }

        #[test]
        fn a_rename_moves_the_entry_the_pin_the_history_and_the_lending() {
            in_own_config(
                "a_rename_moves_the_entry_the_pin_the_history_and_the_lending",
                |dir| {
                    let following = Arc::new(Following::default());
                    install_rename_follower(Arc::clone(&following) as Arc<dyn RenameFollower>);
                    persist_provider_account_selection(
                        dir,
                        PROVIDER,
                        &ProviderAccountSelection::Pinned(name(WORK)),
                    )
                    .unwrap();
                    save_provider_account_health(
                        dir,
                        &StoredProviderAccountHealth {
                            provider: PROVIDER.to_owned(),
                            provider_account: WORK.to_owned(),
                            windows: Vec::new(),
                            blocked_until: None,
                            blocked_reason: None,
                            observed_at: 0,
                        },
                    )
                    .unwrap();
                    let read = revision(dir);

                    let renamed = rename_provider_account(
                        dir,
                        PROVIDER,
                        Some(&read),
                        Locking::BestEffort,
                        &name(WORK),
                        &name(RENAMED),
                    )
                    .unwrap();

                    assert_eq!(renamed, revision(dir));
                    assert_eq!(entries(), [RENAMED, PERSONAL]);
                    assert_eq!(
                        read_provider_account_selection(dir, PROVIDER),
                        ProviderAccountSelection::Pinned(name(RENAMED))
                    );
                    let health: Vec<String> = load_provider_account_health(dir)
                        .unwrap()
                        .into_iter()
                        .map(|health| health.provider_account)
                        .collect();
                    assert_eq!(health, [RENAMED]);
                    assert_eq!(*following.released.lock().unwrap(), [RENAMED]);
                    assert_eq!(
                        *following.followed.lock().unwrap(),
                        [(PROVIDER.to_owned(), WORK.to_owned(), RENAMED.to_owned())]
                    );
                },
            );
        }

        /// A name another provider account goes by, stored or listed, is
        /// refused before anything moves, as is a name no provider account has.
        #[test]
        fn a_rename_onto_a_name_in_use_changes_nothing() {
            in_own_config("a_rename_onto_a_name_in_use_changes_nothing", |dir| {
                save_key(dir, SAVED);
                let read = revision(dir);

                let refusals = [
                    rename(dir, PERSONAL, WORK),
                    rename(dir, WORK, WORK),
                    rename(dir, WORK, SAVED),
                    rename(dir, SAVED, PERSONAL),
                    rename(dir, NOBODY, RENAMED),
                ]
                .map(|refused| refusal_of(refused.map(drop)));

                assert_eq!(
                    refusals.each_ref().map(Option::as_deref),
                    [
                        Some("ProviderAccountExists"),
                        Some("ProviderAccountExists"),
                        Some("ProviderAccountExists"),
                        Some("ProviderAccountExists"),
                        Some("UnknownProviderAccount"),
                    ]
                );
                assert_eq!(revision(dir), read);
                assert_eq!(entries(), [WORK, PERSONAL]);
            });
        }

        /// A stored provider account renamed onto an entry `providers.toml`
        /// lists signed out fills it, which also finishes a rename that
        /// stopped once it renamed the entry.
        #[test]
        fn a_stored_provider_account_fills_an_entry_listed_signed_out() {
            in_own_config(
                "a_stored_provider_account_fills_an_entry_listed_signed_out",
                |dir| {
                    save_key(dir, SAVED);
                    let mut file = ProvidersFile::load().unwrap();
                    file.upsert_provider_account(
                        PROVIDER,
                        &ProviderAccountDef {
                            name: RENAMED.to_owned(),
                            api_key: None,
                            fallback: false,
                            lend_only: false,
                        },
                    )
                    .unwrap();
                    file.save().unwrap();

                    rename(dir, SAVED, RENAMED).unwrap();

                    let stored = |provider_account: &str| {
                        load_provider_account(
                            dir,
                            &ProviderAccountId::new(PROVIDER, name(provider_account)),
                        )
                        .unwrap()
                        .is_some()
                    };
                    assert_eq!((stored(SAVED), stored(RENAMED)), (false, true));
                    assert_eq!(entries(), [WORK, PERSONAL, RENAMED]);
                },
            );
        }

        fn refuse_history(
            _: &StateDir,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<HistoryMoved, StorageError> {
            Err(StorageError::ProviderAccountsBusy)
        }

        fn pinned(dir: &StateDir) -> ProviderAccountSelection {
            read_provider_account_selection(dir, PROVIDER)
        }

        /// The entry reads its key from a variable, so once it moved the
        /// pool lists the new name signed in, which a fresh rename would
        /// refuse.
        #[test]
        fn the_same_rename_again_finishes_one_that_stopped() {
            in_own_config("the_same_rename_again_finishes_one_that_stopped", |dir| {
                persist_provider_account_selection(
                    dir,
                    PROVIDER,
                    &ProviderAccountSelection::Pinned(name(WORK)),
                )
                .unwrap();
                let read = revision(dir);

                let stopped = rename_provider_account_with(
                    dir,
                    PROVIDER,
                    Some(&read),
                    Locking::BestEffort,
                    &name(WORK),
                    &name(RENAMED),
                    refuse_history,
                );

                assert!(
                    matches!(stopped, Err(PoolChangeError::PartlyRenamed { .. })),
                    "{stopped:?}"
                );
                assert_eq!(entries(), [RENAMED, PERSONAL]);
                assert_eq!(pinned(dir), ProviderAccountSelection::Pinned(name(WORK)));

                rename_provider_account(
                    dir,
                    PROVIDER,
                    Some(&read),
                    Locking::BestEffort,
                    &name(WORK),
                    &name(RENAMED),
                )
                .unwrap();

                assert_eq!(entries(), [RENAMED, PERSONAL]);
                assert_eq!(pinned(dir), ProviderAccountSelection::Pinned(name(RENAMED)));
                assert_eq!(pending_provider_account_rename(dir).unwrap(), None);
            });
        }

        /// A crash right after the rename began leaves only its pending
        /// record, and a rename of another account finishes it first.
        #[test]
        fn another_rename_finishes_one_a_crash_stopped_first() {
            in_own_config("another_rename_finishes_one_a_crash_stopped_first", |dir| {
                save_key(dir, SAVED);
                begin_provider_account_rename(
                    dir,
                    &PendingRename {
                        provider: PROVIDER.to_owned(),
                        from: name(SAVED),
                        to: name(NOBODY),
                    },
                )
                .unwrap();

                rename(dir, WORK, RENAMED).unwrap();

                let stored = |provider_account: &str| {
                    stored(dir, PROVIDER, &name(provider_account)).unwrap()
                };
                assert_eq!((stored(SAVED), stored(NOBODY)), (false, true));
                assert_eq!(entries(), [RENAMED, PERSONAL]);
                assert_eq!(pending_provider_account_rename(dir).unwrap(), None);
            });
        }

        /// A crash after the record moved leaves the pin on the old name:
        /// the pool's first load finishes the rename, unless another change
        /// holds the provider accounts then.
        #[test]
        fn a_pool_that_loads_finishes_a_stopped_rename_no_change_holds() {
            in_own_config(
                "a_pool_that_loads_finishes_a_stopped_rename_no_change_holds",
                |dir| {
                    save_key(dir, SAVED);
                    persist_provider_account_selection(
                        dir,
                        PROVIDER,
                        &ProviderAccountSelection::Pinned(name(SAVED)),
                    )
                    .unwrap();
                    begin_provider_account_rename(
                        dir,
                        &PendingRename {
                            provider: PROVIDER.to_owned(),
                            from: name(SAVED),
                            to: name(NOBODY),
                        },
                    )
                    .unwrap();
                    caudra_storage::provider_accounts::rename_provider_account(
                        dir,
                        PROVIDER,
                        &name(SAVED),
                        &name(NOBODY),
                    )
                    .unwrap();

                    let held = lock_provider_account_edits(dir).unwrap();
                    finish_stopped_rename(dir, PROVIDER);
                    assert_eq!(pinned(dir), ProviderAccountSelection::Pinned(name(SAVED)));
                    assert!(pending_provider_account_rename(dir).unwrap().is_some());
                    drop(held);
                    finish_stopped_rename(dir, PROVIDER);

                    assert_eq!(pinned(dir), ProviderAccountSelection::Pinned(name(NOBODY)));
                    assert_eq!(pending_provider_account_rename(dir).unwrap(), None);
                },
            );
        }

        /// A login that took the new name after a crash stopped the rename
        /// before it moved anything wins: the rename is dropped.
        #[test]
        fn a_stopped_rename_whose_name_a_login_took_is_dropped() {
            in_own_config(
                "a_stopped_rename_whose_name_a_login_took_is_dropped",
                |dir| {
                    save_key(dir, SAVED);
                    let stopped = PendingRename {
                        provider: PROVIDER.to_owned(),
                        from: name(SAVED),
                        to: name(NOBODY),
                    };
                    begin_provider_account_rename(dir, &stopped).unwrap();
                    save_key(dir, NOBODY);

                    let retried = rename(dir, SAVED, NOBODY);

                    assert!(
                        matches!(retried, Err(PoolChangeError::ProviderAccountExists { .. })),
                        "{retried:?}"
                    );
                    assert_eq!(pending_provider_account_rename(dir).unwrap(), None);
                    assert!(stored(dir, PROVIDER, &name(SAVED)).unwrap());
                },
            );
        }

        #[test]
        fn a_change_answers_the_revision_a_new_read_names() {
            in_own_config("a_change_answers_the_revision_a_new_read_names", |dir| {
                let read = editable_provider_accounts(dir).unwrap().revision;
                let change = PoolChange {
                    strategy: Some(SwitchStrategy::Paced),
                    ..pin(PERSONAL)
                };

                let changed =
                    change_pool(dir, PROVIDER, Some(&read), Locking::BestEffort, &change).unwrap();

                let after = editable_provider_accounts(dir).unwrap();
                assert_eq!(after.revision, changed.revision);
                assert_eq!(after.stored.get(PROVIDER), change.selection.as_ref());
            });
        }
    }
}
