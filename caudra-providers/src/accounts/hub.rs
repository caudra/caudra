//! Hub accounts. The hub that manages a node keeps the credentials, as
//! ordinary stored accounts, and lists which of them each node may use.

use caudra_storage::StateDir;
use caudra_storage::accounts::{AccountName, StoredSecret, list_account_providers, list_accounts};
use serde::{Deserialize, Serialize};

use crate::AgentError;
use crate::providers::copilot::auth::CopilotIdentity;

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

#[cfg(test)]
mod tests {
    use caudra_storage::accounts::{AccountId, AccountIdentity, StoredAccount, save_account};
    use caudra_storage::auth::{OAuthTokens, ProviderCredentials};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const CREATED_AT: u64 = 1_767_225_600_000;
    const ACCOUNT: &str = "work";

    fn stored(secret: StoredSecret) -> StoredAccount {
        StoredAccount {
            secret,
            identity: AccountIdentity::default(),
            created_at: CREATED_AT,
        }
    }

    fn oauth() -> StoredSecret {
        StoredSecret::OAuth(OAuthTokens {
            access: "access".into(),
            refresh: "refresh".into(),
            expires: u64::MAX,
            account_id: None,
        })
    }

    fn key() -> StoredSecret {
        StoredSecret::ApiKey(ProviderCredentials {
            api_key: "sk-key".into(),
            host: None,
        })
    }

    #[test_case("anthropic", oauth(), HubAccountKind::Subscription ; "login")]
    #[test_case("openrouter", key(), HubAccountKind::ApiKey ; "key")]
    #[test_case("copilot", key(), HubAccountKind::Subscription ; "copilot_token")]
    fn the_vault_lists_each_account_by_how_it_signs_in(
        provider: &str,
        secret: StoredSecret,
        expected: HubAccountKind,
    ) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let name = AccountName::new(ACCOUNT).unwrap();
        save_account(
            &dir,
            &AccountId::new(provider, name.clone()),
            &stored(secret),
        )
        .unwrap();

        assert_eq!(
            vault(&dir).unwrap(),
            [VaultAccount {
                provider: provider.to_owned(),
                account: name,
                kind: expected,
            }]
        );
    }
}
