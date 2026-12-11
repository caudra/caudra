use std::fmt;

use caudra_storage::StateDir;
use caudra_storage::auth::OAuthTokens;
use caudra_storage::provider_accounts::{
    AccountIdentity, ProviderAccountId, ProviderAccountName, StoredProviderAccount, StoredSecret,
};
use sha2::{Digest, Sha256};

use crate::AgentError;
use crate::model::Billing;
use crate::providers::copilot::auth::CopilotIdentity;

const FINGERPRINT_HEX_CHARS: usize = 12;
const MASK_EDGE_CHARS: usize = 4;
const MASKED_SHORT_KEY: &str = "****";

/// The secret one credential signs requests with.
#[derive(Clone, PartialEq, Eq)]
pub enum CredentialSecret {
    OAuth(OAuthTokens),
    ApiKey {
        key: String,
        host: Option<String>,
    },
    /// Local servers, gateways, and script or cloud-SDK providers that bring
    /// their own auth.
    Keyless,
}

impl From<StoredSecret> for CredentialSecret {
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
    /// `auth/credentials/<provider>/<name>.json`.
    Stored,
    /// The same file in the credential store at this root rather than this
    /// process's own, as a hub reads its vault. Never pooled.
    StoredAt(StateDir),
    /// The named environment variable.
    Env(String),
    /// The provider-level `api_key` in `providers.toml`.
    Config,
    /// What hub `hub` lends for its credential `credential`, held in memory only.
    Hub {
        hub: String,
        credential: ProviderAccountName,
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

/// Everything a provider instance needs to sign requests as one credential. A
/// provider never reads storage or the environment for its credential itself.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedCredential {
    pub id: ProviderAccountId,
    pub secret: CredentialSecret,
    pub source: CredentialSource,
    pub identity: AccountIdentity,
}

impl ResolvedCredential {
    pub fn stored(id: ProviderAccountId, credential: StoredProviderAccount) -> Self {
        Self {
            id,
            secret: credential.secret.into(),
            source: CredentialSource::Stored,
            identity: credential.identity,
        }
    }

    /// `credential` as the credential store at `store` holds it, which refreshes
    /// and re-reads its tokens there.
    pub fn stored_at(
        store: StateDir,
        id: ProviderAccountId,
        credential: StoredProviderAccount,
    ) -> Self {
        Self {
            source: CredentialSource::StoredAt(store),
            ..Self::stored(id, credential)
        }
    }

    /// A Copilot GitHub token signs in to a subscription just as a login does.
    pub fn billing(&self) -> Billing {
        Billing::from_oauth(
            self.is_oauth() || CopilotIdentity::from_slug(&self.id.provider).is_some(),
        )
    }

    pub fn is_oauth(&self) -> bool {
        matches!(self.secret, CredentialSecret::OAuth(_))
    }

    pub fn oauth_tokens(&self) -> Option<&OAuthTokens> {
        match &self.secret {
            CredentialSecret::OAuth(tokens) => Some(tokens),
            CredentialSecret::ApiKey { .. } | CredentialSecret::Keyless => None,
        }
    }

    pub fn optional_api_key(&self) -> Option<&str> {
        match &self.secret {
            CredentialSecret::ApiKey { key, .. } => Some(key),
            CredentialSecret::OAuth(_) | CredentialSecret::Keyless => None,
        }
    }

    pub fn api_key(&self) -> Result<&str, AgentError> {
        self.optional_api_key().ok_or_else(|| AgentError::Config {
            message: format!("credential {} has no API key", self.id),
        })
    }

    pub fn host(&self) -> Option<&str> {
        match &self.secret {
            CredentialSecret::ApiKey { host, .. } => host.as_deref(),
            CredentialSecret::OAuth(_) | CredentialSecret::Keyless => None,
        }
    }

    /// Stable across token refreshes and different for a replaced API key,
    /// so a cached provider instance is rebuilt only when it must be.
    pub fn fingerprint(&self) -> String {
        match &self.secret {
            CredentialSecret::OAuth(_) => "oauth".to_owned(),
            CredentialSecret::Keyless => "keyless".to_owned(),
            CredentialSecret::ApiKey { key, host } => {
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

impl fmt::Debug for ResolvedCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedCredential")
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

    use super::{CredentialSecret, CredentialSource, ResolvedCredential};

    pub(crate) fn api_key_credential(provider: &str, name: &str, key: &str) -> ResolvedCredential {
        ResolvedCredential {
            id: ProviderAccountId::new(provider, ProviderAccountName::new(name).unwrap()),
            secret: CredentialSecret::ApiKey {
                key: key.to_owned(),
                host: None,
            },
            source: CredentialSource::Stored,
            identity: AccountIdentity::default(),
        }
    }

    pub(crate) fn keyless_credential(provider: &str) -> ResolvedCredential {
        ResolvedCredential {
            id: ProviderAccountId::new(provider, ProviderAccountName::new("default").unwrap()),
            secret: CredentialSecret::Keyless,
            source: CredentialSource::Config,
            identity: AccountIdentity::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::provider_accounts::{ProviderAccountName, StoredProviderAccount};
    use test_case::test_case;

    use super::test_support::api_key_credential;
    use super::*;

    const SECRET: &str = "sk-ant-secret-value-1234";
    const ACCESS: &str = "access-token";
    const CREATED_AT: u64 = 1_767_225_600_000;

    fn oauth_credential(provider: &str) -> ResolvedCredential {
        ResolvedCredential::stored(
            ProviderAccountId::new(provider, ProviderAccountName::new("personal").unwrap()),
            StoredProviderAccount {
                secret: StoredSecret::OAuth(OAuthTokens {
                    access: ACCESS.into(),
                    refresh: ACCESS.into(),
                    expires: u64::MAX,
                    account_id: None,
                }),
                identity: AccountIdentity::default(),
                created_at: CREATED_AT,
            },
        )
    }

    #[test_case(oauth_credential("anthropic"), Billing::Subscription ; "login")]
    #[test_case(api_key_credential("anthropic", "team", SECRET), Billing::Api ; "api_key")]
    #[test_case(api_key_credential("copilot", "team", SECRET), Billing::Subscription ; "copilot_token")]
    #[test_case(api_key_credential("copilot-enterprise", "team", SECRET), Billing::Subscription ; "copilot_enterprise_token")]
    fn billing_follows_how_the_credential_signs_in(
        credential: ResolvedCredential,
        expected: Billing,
    ) {
        assert_eq!(credential.billing(), expected);
    }

    #[test]
    fn debug_never_shows_the_secret() {
        let credential = api_key_credential("anthropic", "team", SECRET);
        assert!(!format!("{credential:?}").contains(SECRET));
    }

    #[test_case("sk-ant-secret-value-1234", "sk-a…1234" ; "long")]
    #[test_case("short", "****" ; "short")]
    fn keys_are_masked(key: &str, expected: &str) {
        let credential = api_key_credential("anthropic", "team", key);
        assert_eq!(credential.masked_key().as_deref(), Some(expected));
    }

    #[test]
    fn fingerprints_follow_the_key() {
        let first = api_key_credential("anthropic", "team", SECRET);
        let same = api_key_credential("anthropic", "team", SECRET);
        let other = api_key_credential("anthropic", "team", "sk-other");
        assert_eq!(first.fingerprint(), same.fingerprint());
        assert_ne!(first.fingerprint(), other.fingerprint());
    }
}
