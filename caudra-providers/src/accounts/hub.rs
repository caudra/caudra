//! Hub accounts. The hub that manages a node keeps the credentials, as
//! ordinary stored accounts, and lists which of them each node may use. A
//! node holds only what the hub lends, in memory, through the process-wide
//! [`HubCredentials`] its link client installs, and only the hub ever
//! refreshes a token.

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use caudra_storage::StateDir;
use caudra_storage::accounts::{
    AccountId, AccountName, StoredAccountHealth, StoredSecret, list_account_providers,
    list_accounts, load_account,
};
use caudra_storage::auth::OAuthTokens;
use serde::{Deserialize, Serialize};

use super::credential::AccountSecret;
use crate::AgentError;
use crate::providers::copilot::auth::CopilotIdentity;
use crate::providers::oauth::{RefreshReason, refresh_from_storage};
use crate::providers::{anthropic, openai, xai};

type Refresh = fn(&OAuthTokens) -> Result<OAuthTokens, AgentError>;

/// How a hub account signs in, which is all a node learns of it before a
/// lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubAccountKind {
    Subscription,
    ApiKey,
}

/// One account the hub stores, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultAccount {
    pub provider: String,
    pub account: AccountName,
    pub kind: HubAccountKind,
}

/// One of a hub's accounts this node may use, as the node keeps it: by the
/// hub's id and the hub's own name for the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubAssignment {
    pub hub: String,
    pub provider: String,
    pub account: AccountName,
    pub kind: HubAccountKind,
}

/// What a hub lent for one of its accounts: an access token without the
/// refresh token that renews it, or an API key.
#[derive(Clone, PartialEq, Eq)]
pub enum Lease {
    Access(OAuthTokens),
    ApiKey { key: String, host: Option<String> },
}

impl fmt::Debug for Lease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Access(_) => "Lease::Access",
            Self::ApiKey { .. } => "Lease::ApiKey",
        })
    }
}

impl From<Lease> for AccountSecret {
    fn from(lease: Lease) -> Self {
        match lease {
            Lease::Access(tokens) => Self::OAuth(tokens),
            Lease::ApiKey { key, host } => Self::ApiKey { key, host },
        }
    }
}

/// A node's view of the hubs that lend it accounts. The link client
/// implements it, so this crate never depends on the server.
pub trait HubCredentials: Send + Sync {
    /// The accounts this node may use, as last told, while a hub is
    /// unreachable too.
    fn assigned(&self) -> Vec<HubAssignment>;

    /// The lease held now, without asking the hub.
    fn held(&self, hub: &str, provider: &str, account: &AccountName) -> Option<Lease>;

    /// Asks the hub for a lease. `rejected` is the access token a provider
    /// refused. Blocks, so async code calls it off the runtime's workers.
    fn lease(
        &self,
        hub: &str,
        provider: &str,
        account: &AccountName,
        rejected: Option<&str>,
    ) -> Result<Lease, AgentError>;

    /// Tells the hub what this node last read of the account's quota.
    fn report_quota(
        &self,
        hub: &str,
        provider: &str,
        account: &AccountName,
        reading: &StoredAccountHealth,
    );
}

static HUB_CREDENTIALS: RwLock<Option<Arc<dyn HubCredentials>>> = RwLock::new(None);

/// Makes `hub` the source of every hub account this process lists.
pub fn install_hub_credentials(hub: Arc<dyn HubCredentials>) {
    *HUB_CREDENTIALS
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(hub);
    super::registry::invalidate(None);
}

pub(crate) fn hub_credentials() -> Option<Arc<dyn HubCredentials>> {
    HUB_CREDENTIALS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Every account stored in `dir`, by provider then name. A Copilot token
/// signs in to a subscription just as a login does.
pub fn vault(dir: &StateDir) -> Result<Vec<VaultAccount>, AgentError> {
    let mut listed = Vec::new();
    for provider in list_account_providers(dir)? {
        for (account, stored) in list_accounts(dir, &provider)? {
            let kind = match stored.secret {
                StoredSecret::OAuth(_) => HubAccountKind::Subscription,
                StoredSecret::ApiKey(_) if CopilotIdentity::from_slug(&provider).is_some() => {
                    HubAccountKind::Subscription
                }
                StoredSecret::ApiKey(_) => HubAccountKind::ApiKey,
            };
            listed.push(VaultAccount {
                provider: provider.clone(),
                account,
                kind,
            });
        }
    }
    Ok(listed)
}

/// What the hub whose store is `dir` lends for `provider`'s `account`, or
/// `None` when it stores no such account. A subscription's token is renewed
/// here, under the account's lock, when it is near expiry or when
/// `rejected` is still the current one, so however many nodes ask, one
/// refresh runs. A stale rejection gets the current token back.
pub fn lend(
    dir: &StateDir,
    provider: &str,
    account: &AccountName,
    rejected: Option<&str>,
) -> Result<Option<Lease>, AgentError> {
    let refresh: Option<Refresh> = match provider {
        anthropic::PROVIDER => Some(anthropic::auth::refresh_tokens),
        openai::auth::PROVIDER => Some(openai::auth::refresh_tokens),
        xai::auth::PROVIDER => Some(xai::auth::refresh_tokens),
        _ => None,
    };
    lend_with(
        dir,
        &AccountId::new(provider, account.clone()),
        rejected,
        refresh,
    )
}

fn lend_with(
    dir: &StateDir,
    id: &AccountId,
    rejected: Option<&str>,
    refresh: Option<Refresh>,
) -> Result<Option<Lease>, AgentError> {
    let Some(stored) = load_account(dir, id)? else {
        return Ok(None);
    };
    let tokens = match stored.secret {
        StoredSecret::ApiKey(credentials) => {
            return Ok(Some(Lease::ApiKey {
                key: credentials.api_key,
                host: credentials.host,
            }));
        }
        StoredSecret::OAuth(tokens) => tokens,
    };
    let rejected: Vec<String> = rejected.map(str::to_owned).into_iter().collect();
    let fresh = match refresh {
        Some(refresh) => {
            refresh_from_storage(dir, id, RefreshReason::for_rejected(&rejected), refresh)?
        }
        None => tokens,
    };
    Ok(Some(Lease::Access(OAuthTokens {
        refresh: String::new(),
        ..fresh
    })))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use caudra_storage::accounts::{AccountIdentity, StoredAccount, save_account};
    use caudra_storage::auth::ProviderCredentials;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const CREATED_AT: u64 = 1_767_225_600_000;
    const ACCOUNT: &str = "work";
    const MISSING: &str = "missing";
    const KEY_PROVIDER: &str = "openrouter";
    const ACCESS: &str = "access-canary";
    const REFRESH: &str = "refresh-canary";
    const STALE_ACCESS: &str = "stale-access";
    const KEY: &str = "sk-key";
    const RENEWED: &str = "renewed-access";
    const NODES: usize = 8;

    static REFRESHES: AtomicUsize = AtomicUsize::new(0);

    fn stored(secret: StoredSecret) -> StoredAccount {
        StoredAccount {
            secret,
            identity: AccountIdentity::default(),
            created_at: CREATED_AT,
        }
    }

    fn oauth() -> StoredSecret {
        StoredSecret::OAuth(OAuthTokens {
            access: ACCESS.into(),
            refresh: REFRESH.into(),
            expires: u64::MAX,
            account_id: None,
        })
    }

    fn key() -> StoredSecret {
        StoredSecret::ApiKey(ProviderCredentials {
            api_key: KEY.into(),
            host: None,
        })
    }

    fn saved(provider: &str, secret: StoredSecret) -> (TempDir, StateDir, AccountName) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let name = AccountName::new(ACCOUNT).unwrap();
        save_account(
            &dir,
            &AccountId::new(provider, name.clone()),
            &stored(secret),
        )
        .unwrap();
        (temp, dir, name)
    }

    #[test_case("anthropic", oauth(), HubAccountKind::Subscription ; "login")]
    #[test_case(KEY_PROVIDER, key(), HubAccountKind::ApiKey ; "key")]
    #[test_case("copilot", key(), HubAccountKind::Subscription ; "copilot_token")]
    fn the_vault_lists_each_account_by_how_it_signs_in(
        provider: &str,
        secret: StoredSecret,
        expected: HubAccountKind,
    ) {
        let (_temp, dir, name) = saved(provider, secret);

        assert_eq!(
            vault(&dir).unwrap(),
            [VaultAccount {
                provider: provider.to_owned(),
                account: name,
                kind: expected,
            }]
        );
    }

    #[test]
    fn a_lease_carries_the_access_token_and_never_the_refresh_token() {
        let (_temp, dir, name) = saved(anthropic::PROVIDER, oauth());

        let lease = lend(&dir, anthropic::PROVIDER, &name, None)
            .unwrap()
            .unwrap();

        let Lease::Access(tokens) = lease else {
            panic!("expected an access lease");
        };
        assert_eq!(tokens.access, ACCESS);
        assert!(tokens.refresh.is_empty());
    }

    /// A node that reports a token the hub already replaced gets the
    /// current one back with no refresh, which would fail here for want of
    /// a network.
    #[test]
    fn a_stale_rejection_gets_the_current_token_without_a_refresh() {
        let (_temp, dir, name) = saved(anthropic::PROVIDER, oauth());

        let lease = lend(&dir, anthropic::PROVIDER, &name, Some(STALE_ACCESS))
            .unwrap()
            .unwrap();

        let Lease::Access(tokens) = lease else {
            panic!("expected an access lease");
        };
        assert_eq!(tokens.access, ACCESS);
    }

    fn counted_refresh(tokens: &OAuthTokens) -> Result<OAuthTokens, AgentError> {
        REFRESHES.fetch_add(1, Ordering::SeqCst);
        Ok(OAuthTokens {
            access: RENEWED.into(),
            ..tokens.clone()
        })
    }

    /// Every node that saw the same token refused asks at once, as the
    /// links of many nodes and processes do, and the hub renews it once.
    #[test]
    fn many_nodes_rejecting_one_token_renew_it_once() {
        let (_temp, dir, name) = saved(anthropic::PROVIDER, oauth());
        let id = AccountId::new(anthropic::PROVIDER, name);

        let leases: Vec<Option<Lease>> = thread::scope(|scope| {
            let asking: Vec<_> = (0..NODES)
                .map(|_| {
                    scope.spawn(|| {
                        lend_with(&dir, &id, Some(ACCESS), Some(counted_refresh)).unwrap()
                    })
                })
                .collect();
            asking
                .into_iter()
                .map(|asked| asked.join().unwrap())
                .collect()
        });

        assert_eq!(REFRESHES.load(Ordering::SeqCst), 1);
        for lease in leases {
            let Some(Lease::Access(tokens)) = lease else {
                panic!("expected an access lease");
            };
            assert_eq!(tokens.access, RENEWED);
        }
    }

    #[test]
    fn a_key_is_lent_as_stored() {
        let (_temp, dir, name) = saved(KEY_PROVIDER, key());

        assert_eq!(
            lend(&dir, KEY_PROVIDER, &name, None).unwrap(),
            Some(Lease::ApiKey {
                key: KEY.into(),
                host: None,
            })
        );
    }

    #[test]
    fn an_account_the_hub_does_not_store_lends_nothing() {
        let (_temp, dir, _) = saved(KEY_PROVIDER, key());

        let missing = AccountName::new(MISSING).unwrap();
        assert_eq!(lend(&dir, KEY_PROVIDER, &missing, None).unwrap(), None);
    }

    #[test]
    fn a_lease_never_prints_its_secret() {
        let lease = Lease::ApiKey {
            key: KEY.into(),
            host: None,
        };

        assert!(!format!("{lease:?}").contains(KEY));
    }
}
