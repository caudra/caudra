//! Changes the user makes to a provider's accounts, shared by `caudra auth`,
//! `/accounts`, and the hub's `manage/accounts`. Each keeps the stored
//! credential, its quota readings, the `providers.toml` entry, and the saved
//! selection in step, then makes every routed provider of the slug re-read
//! its pool.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::sync::{Mutex, PoisonError};

use caudra_config::atomic_file::Locking;
use caudra_config::providers::{
    AccountDef, AccountsConfigError, MIN_PROVIDER_ORDER, ProvidersFile, ProvidersFileError,
    QuotaWindowName, SwitchStrategy, SwitchingDef,
};
use caudra_storage::accounts::{
    AccountId, AccountName, AccountSelection, delete_account, delete_account_health, load_account,
    persist_account_selection, read_account_selection, read_account_selections,
    rename_account_health,
};
use caudra_storage::private_file::FileRevision;
use caudra_storage::{StateDir, StorageError};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::registry::{
    AccountKind, AccountStatus, PoolStatus, follow_rename, invalidate, listed_providers,
    pool_status, select_account,
};
use crate::AgentError;

const REVISION_SEPARATOR: &[u8] = &[0];

/// Holds this process's revision-checked edits apart, so two never pass the
/// check together.
static CHECKED_EDITS: Mutex<()> = Mutex::new(());

/// One change of a provider's accounts, as the hub's `manage/accounts` asks
/// for it. Each `None` keeps what is there.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PoolChange {
    pub selection: Option<AccountSelection>,
    pub strategy: Option<SwitchStrategy>,
    pub switch_below: Option<u8>,
    pub prefer_below: Option<u8>,
    /// `Some(None)` watches every window.
    pub windows: Option<Option<Vec<QuotaWindowName>>>,
    /// Every [`orderable`] account, first to last.
    pub order: Option<Vec<String>>,
    pub fallback: BTreeMap<String, bool>,
}

impl PoolChange {
    fn switching(&self) -> bool {
        self.strategy.is_some()
            || self.switch_below.is_some()
            || self.prefer_below.is_some()
            || self.windows.is_some()
    }

    /// Refuses what `pool` cannot take, before anything is written:
    /// thresholds out of order, a pin of an account it lacks or that is
    /// signed out, an order that is not every saved account once, and
    /// `fallback` on what is not a saved key.
    pub fn check(&self, pool: &PoolStatus) -> Result<(), PoolChangeError> {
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
        let account = |name: &str| {
            pool.accounts
                .iter()
                .find(|account| account.name == name)
                .ok_or_else(|| PoolChangeError::UnknownAccount {
                    provider: provider.clone(),
                    name: name.to_owned(),
                })
        };
        if let Some(AccountSelection::Pinned(name)) = &self.selection
            && account(name.as_str())?.kind == AccountKind::SignedOut
        {
            return Err(PoolChangeError::SignedOut {
                provider: provider.clone(),
                name: name.to_string(),
            });
        }
        if let Some(order) = &self.order {
            let mut seen = HashSet::new();
            for name in order {
                let listed = account(name)?;
                if listed.hub_account.is_some() {
                    return Err(PoolChangeError::HubAccount {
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
            if pool
                .accounts
                .iter()
                .any(|account| orderable(account) && !seen.contains(account.name.as_str()))
            {
                return Err(PoolChangeError::Stale);
            }
        }
        for name in self.fallback.keys() {
            if !takes_fallback(account(name)?) {
                return Err(PoolChangeError::NotAKey {
                    provider: provider.clone(),
                    name: name.clone(),
                });
            }
        }
        Ok(())
    }
}

/// Why a [`change_pool`] or [`change_provider_order`] changed nothing.
#[derive(Debug, Error)]
pub enum PoolChangeError {
    #[error("the accounts changed since they were read")]
    Stale,
    #[error("no provider named `{0}` has accounts here")]
    UnknownProvider(String),
    #[error("{provider} has no account named `{name}`")]
    UnknownAccount { provider: String, name: String },
    #[error("{provider} account `{name}` is signed out, so it cannot be pinned")]
    SignedOut { provider: String, name: String },
    #[error(
        "{provider} account `{name}` is lent by a hub, so it is always tried after this machine's own"
    )]
    HubAccount { provider: String, name: String },
    #[error("{provider} account `{name}` is not a saved account, so it is always tried after them")]
    NotOrderable { provider: String, name: String },
    #[error("the order lists `{name}` more than once")]
    Repeated { name: String },
    #[error("{provider} account `{name}` is not a saved API key, so it takes no fallback")]
    NotAKey { provider: String, name: String },
    #[error(transparent)]
    Switching(#[from] AccountsConfigError),
    #[error(transparent)]
    File(#[from] ProvidersFileError),
    #[error(transparent)]
    Selection(#[from] StorageError),
    #[error(transparent)]
    Pool(#[from] AgentError),
}

/// What a remote editor names the accounts at: one hash over
/// `providers.toml` as `file` read it, none when it did not load, and every
/// provider's saved selection.
pub fn accounts_revision(dir: &StateDir, file: Option<&ProvidersFile>) -> String {
    let mut hasher = Sha256::new();
    if let Some(FileRevision::Present(digest)) = file.and_then(ProvidersFile::revision) {
        hasher.update(digest);
    }
    for (provider, selection) in read_account_selections(dir) {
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

/// Makes `change` to `provider`'s accounts in one write of `providers.toml`,
/// then saves the selection. With `expected`, refuses unless the accounts
/// are still at that [`accounts_revision`].
pub fn change_pool(
    dir: &StateDir,
    provider: &str,
    expected: Option<&str>,
    locking: Locking,
    change: &PoolChange,
) -> Result<PoolChanged, PoolChangeError> {
    let _checked = CHECKED_EDITS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut file = ProvidersFile::load()?;
    if expected.is_some_and(|expected| accounts_revision(dir, Some(&file)) != expected) {
        return Err(PoolChangeError::Stale);
    }
    if !listed_providers().iter().any(|listed| listed == provider) {
        return Err(PoolChangeError::UnknownProvider(provider.to_owned()));
    }
    let pool = pool_status(provider, None)?;
    change.check(&pool)?;
    if change.order.is_some() || !change.fallback.is_empty() {
        list_saved_accounts(&mut file, &pool)?;
    }
    if let Some(order) = &change.order {
        for (index, name) in order.iter().enumerate() {
            let at = file
                .get(provider)
                .and_then(|definition| {
                    definition
                        .accounts
                        .iter()
                        .position(|account| &account.name == name)
                })
                .unwrap_or(index);
            file.move_account(provider, name, offset(at, index));
        }
    }
    for (name, fallback) in &change.fallback {
        let entry = file
            .get(provider)
            .and_then(|definition| {
                definition
                    .accounts
                    .iter()
                    .find(|account| &account.name == name)
            })
            .map(|entry| AccountDef {
                fallback: *fallback,
                ..entry.clone()
            });
        if let Some(entry) = entry {
            file.upsert_account(provider, &entry)?;
        }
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
    if change.switching() || change.order.is_some() || !change.fallback.is_empty() {
        file.save_with(locking)?;
    }
    if let Some(selection) = &change.selection {
        select_account(dir, provider, selection)?;
    }
    invalidate(Some(provider));
    Ok(PoolChanged {
        revision: accounts_revision(dir, Some(&file)),
        overridden: pool.overridden,
    })
}

/// [`set_provider_order`] while the accounts are still at `expected`.
/// Answers the revision after.
pub fn change_provider_order(
    dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    providers: &[String],
) -> Result<String, PoolChangeError> {
    let _checked = CHECKED_EDITS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut file = ProvidersFile::load()?;
    if expected.is_some_and(|expected| accounts_revision(dir, Some(&file)) != expected) {
        return Err(PoolChangeError::Stale);
    }
    let listed = listed_providers();
    if let Some(unknown) = providers.iter().find(|provider| !listed.contains(provider)) {
        return Err(PoolChangeError::UnknownProvider(unknown.clone()));
    }
    file.set_provider_order(kept_order(providers))?;
    file.save_with(locking)?;
    invalidate(None);
    Ok(accounts_revision(dir, Some(&file)))
}

fn offset(from: usize, to: usize) -> isize {
    isize::try_from(to).unwrap_or(isize::MAX) - isize::try_from(from).unwrap_or(isize::MAX)
}

/// What signing out of an account undid besides its credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedOut {
    /// A credential was stored for it.
    pub had_credential: bool,
    /// It was the pinned account, so the provider is back on Auto.
    pub unpinned: bool,
}

/// Renames the stored credential, its quota readings, its `providers.toml`
/// entry, and the pin on it, whichever of them exist. Conversations on it
/// stay on it.
pub fn rename_account(
    dir: &StateDir,
    provider: &str,
    from: &AccountName,
    to: &AccountName,
) -> Result<(), AgentError> {
    let mut file = ProvidersFile::load().map_err(config_error)?;
    let configured = file.get(provider).is_some_and(|definition| {
        definition
            .accounts
            .iter()
            .any(|account| account.name == from.as_str())
    });
    let stored = load_account(dir, &AccountId::new(provider, from.clone()))?.is_some();
    if !configured && !stored {
        return Err(missing(provider, from));
    }
    if stored {
        caudra_storage::accounts::rename_account(dir, provider, from, to)?;
        rename_account_health(dir, provider, from.as_str(), to.as_str())?;
    }
    if configured {
        file.rename_account(provider, from.as_str(), to.as_str())
            .and_then(|()| file.save())
            .map_err(config_error)?;
    }
    if read_account_selection(dir, provider) == AccountSelection::Pinned(from.clone()) {
        persist_account_selection(dir, provider, &AccountSelection::Pinned(to.clone()))?;
    }
    follow_rename(provider, from, to);
    invalidate(Some(provider));
    Ok(())
}

/// Deletes the stored credential and quota readings of `name`, leaving any
/// `providers.toml` entry to list it as signed out. A pin on it falls back
/// to Auto, since requests could only fail while it stood.
pub fn sign_out(
    dir: &StateDir,
    provider: &str,
    name: &AccountName,
) -> Result<SignedOut, AgentError> {
    let had_credential = delete_account(dir, &AccountId::new(provider, name.clone()))?;
    delete_account_health(dir, provider, name.as_str())?;
    let unpinned = read_account_selection(dir, provider) == AccountSelection::Pinned(name.clone());
    if unpinned {
        persist_account_selection(dir, provider, &AccountSelection::Auto)?;
    }
    invalidate(Some(provider));
    Ok(SignedOut {
        had_credential,
        unpinned,
    })
}

/// [`sign_out`], and the `providers.toml` entry goes too.
pub fn forget_account(
    dir: &StateDir,
    provider: &str,
    name: &AccountName,
) -> Result<SignedOut, AgentError> {
    let mut file = ProvidersFile::load().map_err(config_error)?;
    if file.remove_account(provider, name.as_str()) {
        file.save().map_err(config_error)?;
    }
    sign_out(dir, provider, name)
}

/// Moves `name` by `offset` places in the order Auto tries the accounts,
/// towards the front when negative. That order lives in `providers.toml`, so
/// the saved accounts it does not list yet join it first, in the order they
/// are tried now. False when the account was already at that end.
pub fn move_account(provider: &str, name: &AccountName, offset: isize) -> Result<bool, AgentError> {
    let pool = pool_status(provider, None)?;
    let account = pool
        .accounts
        .iter()
        .find(|account| account.name == name.as_str())
        .ok_or_else(|| missing(provider, name))?;
    if !orderable(account) {
        return Err(AgentError::Config {
            message: format!(
                "{provider} account `{name}` is not a saved account, so it is always tried after them"
            ),
        });
    }
    let mut file = ProvidersFile::load().map_err(config_error)?;
    list_saved_accounts(&mut file, &pool).map_err(config_error)?;
    let moved = file.move_account(provider, name.as_str(), offset);
    if moved {
        file.save().map_err(config_error)?;
        invalidate(Some(provider));
    }
    Ok(moved)
}

/// Keeps the thresholds and windows `[SLUG.switching]` already sets.
pub fn set_strategy(provider: &str, strategy: SwitchStrategy) -> Result<(), AgentError> {
    edit_switching(provider, |switching| switching.strategy = strategy)
}

/// Keeps the strategy and windows `[SLUG.switching]` already sets.
pub fn set_thresholds(
    provider: &str,
    switch_below: u8,
    prefer_below: u8,
) -> Result<(), AgentError> {
    edit_switching(provider, |switching| {
        switching.switch_below = switch_below;
        switching.prefer_below = prefer_below;
    })
}

fn edit_switching(provider: &str, edit: impl FnOnce(&mut SwitchingDef)) -> Result<(), AgentError> {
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
pub fn set_provider_order(providers: &[String]) -> Result<(), AgentError> {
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

/// Adds an entry for each saved account `providers.toml` does not list yet,
/// in the order they are tried now, so a move or a `fallback` changes
/// nothing else about the order.
fn list_saved_accounts(
    file: &mut ProvidersFile,
    pool: &PoolStatus,
) -> Result<(), ProvidersFileError> {
    for account in pool
        .accounts
        .iter()
        .filter(|account| orderable(account) && !account.configured)
    {
        let entry = AccountDef {
            name: account.name.clone(),
            api_key_env: None,
            fallback: false,
        };
        file.upsert_account(&pool.provider, &entry)?;
    }
    Ok(())
}

/// What `providers.toml` can list: its own entries and the credentials
/// `caudra auth login` saved, not the provider key or its variable. A hub's
/// accounts are always tried after them.
pub fn orderable(account: &AccountStatus) -> bool {
    account.hub_account.is_none()
        && (account.configured
            || matches!(
                account.kind,
                AccountKind::Subscription | AccountKind::StoredKey
            ))
}

/// A saved pay-per-token key, whose `fallback` lets Auto move a
/// subscription conversation onto it.
pub fn takes_fallback(account: &AccountStatus) -> bool {
    orderable(account)
        && matches!(
            account.kind,
            AccountKind::StoredKey | AccountKind::EnvKey | AccountKind::ConfigKey
        )
}

fn missing(provider: &str, name: &AccountName) -> AgentError {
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
    use caudra_storage::accounts::{AccountIdentity, SavedSelection, persist_saved_selection};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::accounts::route::AccountTier;
    use crate::model::Billing;

    const PROVIDER: &str = "anthropic";
    const WORK: &str = "work";
    const PERSONAL: &str = "personal";
    const SPARE_KEY: &str = "spare";
    const ENV_KEY: &str = "env-1";
    const LENT: &str = "team-hub";
    const GONE: &str = "gone";
    const HUB: &str = "hub-fingerprint";

    fn account(name: &str, kind: AccountKind) -> AccountStatus {
        AccountStatus {
            name: name.to_owned(),
            hub_account: None,
            kind,
            billing: Billing::Subscription,
            fallback: false,
            configured: false,
            identity: AccountIdentity::default(),
            masked_key: None,
            env_var: None,
            windows: Vec::new(),
            observed_at: 0,
            read_at: 0,
            blocked_until: None,
            tier: AccountTier::Healthy,
            left_percent: None,
            tightest_window: None,
        }
    }

    fn pool() -> PoolStatus {
        PoolStatus {
            provider: PROVIDER.to_owned(),
            selection: AccountSelection::Auto,
            overridden: false,
            strategy: SwitchStrategy::default(),
            switch_below: 5,
            prefer_below: 20,
            windows: None,
            accounts: vec![
                account(WORK, AccountKind::Subscription),
                account(PERSONAL, AccountKind::Subscription),
                account(SPARE_KEY, AccountKind::StoredKey),
                account(ENV_KEY, AccountKind::EnvKey),
                AccountStatus {
                    hub_account: Some(LENT.to_owned()),
                    ..account(LENT, AccountKind::HubSubscription)
                },
                AccountStatus {
                    configured: true,
                    ..account(GONE, AccountKind::SignedOut)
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
    fn every_saved_account_once_is_an_order() {
        assert!(
            order(&[GONE, SPARE_KEY, PERSONAL, WORK])
                .check(&pool())
                .is_ok()
        );
    }

    #[test_case(&[LENT, WORK, PERSONAL, SPARE_KEY, GONE], "HubAccount" ; "a_hub_account")]
    #[test_case(&[ENV_KEY, WORK, PERSONAL, SPARE_KEY, GONE], "NotOrderable" ; "an_environment_key")]
    #[test_case(&[WORK, WORK, PERSONAL, SPARE_KEY, GONE], "Repeated" ; "a_repeat")]
    #[test_case(&[WORK, PERSONAL, SPARE_KEY], "Stale" ; "one_left_out")]
    #[test_case(&["nobody", WORK, PERSONAL, SPARE_KEY, GONE], "UnknownAccount" ; "an_unknown_name")]
    fn an_order_lists_only_this_machines_saved_accounts(names: &[&str], refusal: &str) {
        let refused = order(names).check(&pool()).unwrap_err();

        assert!(format!("{refused:?}").starts_with(refusal), "{refused:?}");
    }

    #[test_case(GONE, false ; "signed_out")]
    #[test_case(LENT, true ; "a_hub_account")]
    #[test_case(ENV_KEY, true ; "an_environment_key")]
    fn a_pin_needs_an_account_signed_in(name: &str, accepted: bool) {
        let change = PoolChange {
            selection: Some(AccountSelection::Pinned(AccountName::new(name).unwrap())),
            ..PoolChange::default()
        };

        assert_eq!(change.check(&pool()).is_ok(), accepted);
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

        assert_eq!(change.check(&pool()).is_ok(), accepted);
    }

    #[test_case(SPARE_KEY, true ; "a_saved_key")]
    #[test_case(WORK, false ; "a_subscription")]
    #[test_case(ENV_KEY, false ; "a_key_no_entry_names")]
    fn fallback_takes_a_saved_key(name: &str, accepted: bool) {
        let change = PoolChange {
            fallback: BTreeMap::from([(name.to_owned(), true)]),
            ..PoolChange::default()
        };

        assert_eq!(change.check(&pool()).is_ok(), accepted);
    }

    /// A pin, a hub pin and Auto each move the revision, so a write made
    /// against the page's read of the selection fails once it changed.
    #[test]
    fn the_revision_follows_the_selection() {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let auto = accounts_revision(&dir, None);
        let pinned = AccountSelection::Pinned(AccountName::new(WORK).unwrap());

        persist_account_selection(&dir, PROVIDER, &pinned).unwrap();
        let pinned_revision = accounts_revision(&dir, None);
        let hub_pin = SavedSelection::Hub {
            hub: HUB.to_owned(),
            account: AccountName::new(WORK).unwrap(),
        };
        persist_saved_selection(&dir, PROVIDER, &hub_pin).unwrap();
        let hub_revision = accounts_revision(&dir, None);
        persist_account_selection(&dir, PROVIDER, &AccountSelection::Auto).unwrap();

        assert_ne!(auto, pinned_revision);
        assert_ne!(pinned_revision, hub_revision);
        assert_eq!(accounts_revision(&dir, None), auto);
    }
}
