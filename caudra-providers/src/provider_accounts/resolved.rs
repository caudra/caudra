use std::fmt;

use caudra_config::limits::{Blocked, EffectiveLimits};
use caudra_storage::StateDir;
use caudra_storage::auth::OAuthTokens;
use caudra_storage::provider_accounts::{
    AccountIdentity, ProviderAccountId, ProviderAccountName, StoredProviderAccount, StoredSecret,
};
use sha2::{Digest, Sha256};

use super::registry::check_account;
use crate::AgentError;
use crate::model::Billing;
use crate::providers::copilot::auth::CopilotIdentity;

const FINGERPRINT_HEX_CHARS: usize = 12;
const MASK_EDGE_CHARS: usize = 4;
const MASKED_SHORT_KEY: &str = "****";

/// The secret one provider account signs requests with.
#[derive(Clone, PartialEq, Eq)]
pub enum ProviderAccountSecret {
    OAuth(OAuthTokens),
    ApiKey {
        key: String,
        host: Option<String>,
    },
    /// Local servers, gateways, and script or cloud-SDK providers that bring
    /// their own auth.
    Keyless,
}

impl From<StoredSecret> for ProviderAccountSecret {
    fn from(secret: StoredSecret) -> Self {
        match secret {
            StoredSecret::OAuth(tokens) => Self::OAuth(tokens),
            StoredSecret::ApiKey(credentials) => Self::ApiKey {
                key: credentials.api_key,
                host: credentials.host,
            },
        }
    }
}

/// Where the secret came from, which decides whether it can be refreshed,
/// renamed, or removed from Caudra.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CredentialSource {
    /// `auth/accounts/<provider>/<name>.json`.
    Stored,
    /// The same file in the provider account store at this root rather than this
    /// process's own, as a hub reads its vault. Never pooled.
    StoredAt(StateDir),
    /// The named environment variable.
    Env(String),
    /// The provider-level `api_key` in `providers.toml`.
    Config,
    /// What hub `hub` lends for its provider account `provider_account`, held in memory only.
    Hub {
        hub: String,
        provider_account: ProviderAccountName,
    },
}

/// Which kinds of credential source a pool takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    Stored,
    Env,
    Config,
    Hub,
}

impl CredentialSource {
    pub fn kind(&self) -> SourceKind {
        match self {
            Self::Stored | Self::StoredAt(_) => SourceKind::Stored,
            Self::Env(_) => SourceKind::Env,
            Self::Config => SourceKind::Config,
            Self::Hub { .. } => SourceKind::Hub,
        }
    }
}

/// Everything a provider instance needs to sign requests as one provider account. A
/// provider never reads storage or the environment for its credential itself.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedProviderAccount {
    pub id: ProviderAccountId,
    pub secret: ProviderAccountSecret,
    pub source: CredentialSource,
    pub identity: AccountIdentity,
}

impl ResolvedProviderAccount {
    pub fn stored(id: ProviderAccountId, provider_account: StoredProviderAccount) -> Self {
        Self {
            id,
            secret: provider_account.secret.into(),
            source: CredentialSource::Stored,
            identity: provider_account.identity,
        }
    }

    /// `provider_account` as the provider account store at `store` holds it, which refreshes
    /// and re-reads its tokens there.
    pub fn stored_at(
        store: StateDir,
        id: ProviderAccountId,
        provider_account: StoredProviderAccount,
    ) -> Self {
        Self {
            source: CredentialSource::StoredAt(store),
            ..Self::stored(id, provider_account)
        }
    }

    /// A Copilot GitHub token signs in to a subscription just as a login does.
    pub fn billing(&self) -> Billing {
        Billing::from_oauth(
            self.is_oauth() || CopilotIdentity::from_slug(&self.id.provider).is_some(),
        )
    }

    /// Refuses this account when `limits` block it.
    pub fn check(&self, limits: &EffectiveLimits) -> Result<(), Blocked> {
        let lent = match &self.source {
            CredentialSource::Hub {
                provider_account, ..
            } => Some(provider_account),
            _ => None,
        };
        check_account(limits, &self.id.provider, &self.id.name, lent)
    }

    pub fn is_oauth(&self) -> bool {
        matches!(self.secret, ProviderAccountSecret::OAuth(_))
    }

    pub fn oauth_tokens(&self) -> Option<&OAuthTokens> {
        match &self.secret {
            ProviderAccountSecret::OAuth(tokens) => Some(tokens),
            ProviderAccountSecret::ApiKey { .. } | ProviderAccountSecret::Keyless => None,
        }
    }

    pub fn optional_api_key(&self) -> Option<&str> {
        match &self.secret {
            ProviderAccountSecret::ApiKey { key, .. } => Some(key),
            ProviderAccountSecret::OAuth(_) | ProviderAccountSecret::Keyless => None,
        }
    }

    pub fn api_key(&self) -> Result<&str, AgentError> {
        self.optional_api_key().ok_or_else(|| AgentError::Config {
            message: format!("provider account {} has no API key", self.id),
        })
    }

    pub fn host(&self) -> Option<&str> {
        match &self.secret {
            ProviderAccountSecret::ApiKey { host, .. } => host.as_deref(),
            ProviderAccountSecret::OAuth(_) | ProviderAccountSecret::Keyless => None,
        }
    }

    /// Stable across token refreshes and different for a replaced API key,
    /// so a cached provider instance is rebuilt only when it must be.
    pub fn fingerprint(&self) -> String {
        match &self.secret {
            ProviderAccountSecret::OAuth(_) => "oauth".to_owned(),
            ProviderAccountSecret::Keyless => "keyless".to_owned(),
            ProviderAccountSecret::ApiKey { key, host } => {
                let mut hasher = Sha256::new();
                hasher.update(key.as_bytes());
                if let Some(host) = host {
                    hasher.update([0]);
                    hasher.update(host.as_bytes());
                }
                let digest = hasher.finalize();
                let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                format!("key:{}", &hex[..FINGERPRINT_HEX_CHARS])
            }
        }
    }

    /// `sk-a…b2c3`, for listings.
    pub fn masked_key(&self) -> Option<String> {
        self.optional_api_key().map(|key| {
            let chars: Vec<char> = key.chars().collect();
            if chars.len() > MASK_EDGE_CHARS * 2 {
                let head: String = chars[..MASK_EDGE_CHARS].iter().collect();
                let tail: String = chars[chars.len() - MASK_EDGE_CHARS..].iter().collect();
                format!("{head}…{tail}")
            } else {
                MASKED_SHORT_KEY.to_owned()
            }
        })
    }
}

impl fmt::Debug for ResolvedProviderAccount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedProviderAccount")
            .field("id", &self.id)
            .field("secret", &self.fingerprint())
            .field("source", &self.source)
            .field("identity", &self.identity)
            .finish()
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use caudra_storage::provider_accounts::{
        AccountIdentity, ProviderAccountId, ProviderAccountName,
    };

    use super::{CredentialSource, ProviderAccountSecret, ResolvedProviderAccount};

    pub(crate) fn api_key_provider_account(
        provider: &str,
        name: &str,
        key: &str,
    ) -> ResolvedProviderAccount {
        ResolvedProviderAccount {
            id: ProviderAccountId::new(provider, ProviderAccountName::new(name).unwrap()),
            secret: ProviderAccountSecret::ApiKey {
                key: key.to_owned(),
                host: None,
            },
            source: CredentialSource::Stored,
            identity: AccountIdentity::default(),
        }
    }

    pub(crate) fn keyless_provider_account(provider: &str) -> ResolvedProviderAccount {
        ResolvedProviderAccount {
            id: ProviderAccountId::new(provider, ProviderAccountName::new("default").unwrap()),
            secret: ProviderAccountSecret::Keyless,
            source: CredentialSource::Config,
            identity: AccountIdentity::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::provider_accounts::{ProviderAccountName, StoredProviderAccount};
    use test_case::test_case;

    use super::test_support::api_key_provider_account;
    use super::*;

    const SECRET: &str = "sk-ant-secret-value-1234";
    const ACCESS: &str = "access-token";
    const CREATED_AT: u64 = 1_767_225_600_000;

    fn oauth_provider_account(provider: &str) -> ResolvedProviderAccount {
        ResolvedProviderAccount::stored(
            ProviderAccountId::new(provider, ProviderAccountName::new("personal").unwrap()),
            StoredProviderAccount {
                secret: StoredSecret::OAuth(OAuthTokens {
                    access: ACCESS.into(),
                    refresh: ACCESS.into(),
                    expires: u64::MAX,
                    refresh_expires: None,
                    account_id: None,
                }),
                identity: AccountIdentity::default(),
                created_at: CREATED_AT,
            },
        )
    }

    #[test_case(oauth_provider_account("anthropic"), Billing::Subscription ; "login")]
    #[test_case(api_key_provider_account("anthropic", "team", SECRET), Billing::Api ; "api_key")]
    #[test_case(api_key_provider_account("copilot", "team", SECRET), Billing::Subscription ; "copilot_token")]
    #[test_case(api_key_provider_account("copilot-enterprise", "team", SECRET), Billing::Subscription ; "copilot_enterprise_token")]
    fn billing_follows_how_the_provider_account_signs_in(
        provider_account: ResolvedProviderAccount,
        expected: Billing,
    ) {
        assert_eq!(provider_account.billing(), expected);
    }

    #[test]
    fn debug_never_shows_the_secret() {
        let provider_account = api_key_provider_account("anthropic", "team", SECRET);
        assert!(!format!("{provider_account:?}").contains(SECRET));
    }

    #[test_case("sk-ant-secret-value-1234", "sk-a…1234" ; "long")]
    #[test_case("short", "****" ; "short")]
    fn keys_are_masked(key: &str, expected: &str) {
        let provider_account = api_key_provider_account("anthropic", "team", key);
        assert_eq!(provider_account.masked_key().as_deref(), Some(expected));
    }

    #[test]
    fn fingerprints_follow_the_key() {
        let first = api_key_provider_account("anthropic", "team", SECRET);
        let same = api_key_provider_account("anthropic", "team", SECRET);
        let other = api_key_provider_account("anthropic", "team", "sk-other");
        assert_eq!(first.fingerprint(), same.fingerprint());
        assert_ne!(first.fingerprint(), other.fingerprint());
    }
}
