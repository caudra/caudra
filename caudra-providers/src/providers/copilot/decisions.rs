//! Copilot as a decision endpoint: the sign-in a Copilot API host takes and
//! the headers Copilot expects beside it.

use std::env;
use std::fmt;

use caudra_config::decisions::{CopilotHost, copilot_host};
use url::Url;

use super::auth::{self, CopilotIdentity};
use super::{
    AGENT_INITIATOR, API_VERSION, API_VERSION_HEADER, EDITOR_VERSION, EDITOR_VERSION_HEADER,
    INITIATOR,
};
use crate::AgentError;
use crate::provider_accounts::{
    CredentialSource, ResolvedProviderAccount, api_key_provider_account,
};

const NOT_A_COPILOT_HOST: &str =
    "a Copilot decision endpoint must be the HTTPS root of a Copilot API host";

/// The GitHub token a Copilot decision endpoint sends.
pub struct DecisionSignIn {
    pub token: String,
    pub source: CredentialSource,
    /// The account as a user reads it, such as `Copilot (default)`.
    pub account: String,
}

impl fmt::Debug for DecisionSignIn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DecisionSignIn")
            .field("token", &"<redacted>")
            .field("source", &self.source)
            .field("account", &self.account)
            .finish()
    }
}

/// The sign-in a decision endpoint at `base_url` sends: the Copilot one for a
/// `githubcopilot.com` host, the Copilot Enterprise one of `<host>` for
/// `copilot-api.<host>`. Read now, so a later login applies to the next
/// engine built.
pub fn decision_sign_in(base_url: &Url) -> Result<DecisionSignIn, AgentError> {
    let host = copilot_host(base_url).ok_or_else(|| config_error(NOT_A_COPILOT_HOST.into()))?;
    let identity = identity_of(host);
    let provider_account = api_key_provider_account(identity.slug(), None).ok_or_else(|| {
        config_error(format!(
            "{}: {}",
            identity.display_name(),
            auth::not_authenticated(identity)
        ))
    })?;
    sign_in(host, &provider_account, |name| env::var(name).ok())
}

/// The account that pays for the requests to a Copilot decision endpoint at
/// `base_url`, the way limits name it.
pub fn decision_account(base_url: &Url) -> Option<String> {
    let identity = identity_of(copilot_host(base_url)?);
    let provider_account = api_key_provider_account(identity.slug(), None)?;
    Some(provider_account.id.to_string())
}

/// The base URL of the signed-in Copilot Enterprise account's API, for the
/// `copilot-enterprise` preset.
pub fn enterprise_decision_base_url() -> Option<String> {
    let identity = CopilotIdentity::Enterprise;
    let provider_account = api_key_provider_account(identity.slug(), None)?;
    auth::provider_accounts_with_env(identity, &provider_account)
        .ok()?
        .host
        .map(|host| host.api_endpoint())
}

/// What Copilot expects beside the token on every decision request.
pub fn decision_headers() -> [(&'static str, &'static str); 3] {
    [
        (EDITOR_VERSION, EDITOR_VERSION_HEADER),
        (API_VERSION, API_VERSION_HEADER),
        (INITIATOR, AGENT_INITIATOR),
    ]
}

fn identity_of(host: CopilotHost<'_>) -> CopilotIdentity {
    match host {
        CopilotHost::Public => CopilotIdentity::Public,
        CopilotHost::Enterprise(_) => CopilotIdentity::Enterprise,
    }
}

/// `provider_account`'s token, only while it is for the account `host` serves.
fn sign_in(
    host: CopilotHost<'_>,
    provider_account: &ResolvedProviderAccount,
    read_env: impl Fn(&str) -> Option<String>,
) -> Result<DecisionSignIn, AgentError> {
    let identity = identity_of(host);
    let credentials = auth::credentials_from(identity, provider_account, read_env)?;
    let signed_in = credentials.host.as_ref().map(|host| host.as_str());
    let wanted = match host {
        CopilotHost::Public => None,
        CopilotHost::Enterprise(host) => Some(host),
    };
    if signed_in != wanted {
        return Err(config_error(format!(
            "the signed-in {} account is for {}, not {}; run `caudra auth login {}`",
            identity.display_name(),
            signed_in.unwrap_or("github.com"),
            wanted.unwrap_or("github.com"),
            identity.slug()
        )));
    }
    let who = match &provider_account.source {
        CredentialSource::Env(variable) => variable.clone(),
        CredentialSource::Hub { hub, .. } => format!("lent by {hub}"),
        _ => provider_account
            .identity
            .email
            .clone()
            .unwrap_or_else(|| provider_account.id.name.to_string()),
    };
    Ok(DecisionSignIn {
        token: credentials.token,
        source: provider_account.source.clone(),
        account: format!("{} ({who})", identity.display_name()),
    })
}

fn config_error(message: String) -> AgentError {
    AgentError::Config { message }
}

#[cfg(test)]
mod tests {
    use caudra_config::decisions::CopilotHost;
    use caudra_storage::provider_accounts::{
        AccountIdentity, ProviderAccountId, ProviderAccountName,
    };
    use test_case::test_case;

    use super::sign_in;
    use crate::provider_accounts::{
        CredentialSource, ProviderAccountSecret, ResolvedProviderAccount,
    };
    use crate::providers::copilot::auth::ENTERPRISE_HOST_ENV;
    use crate::providers::copilot::{
        ENTERPRISE_SLUG, ENTERPRISE_TOKEN_ENV, PUBLIC_SLUG, PUBLIC_TOKEN_ENV,
    };

    const TOKEN: &str = "gho_decision-test-token";
    const TENANT: &str = "company.ghe.com";
    const OTHER_TENANT: &str = "other.ghe.com";
    const MISMATCH: &str = "account is for";

    fn provider_account(
        provider: &str,
        host: Option<&str>,
        source: CredentialSource,
    ) -> ResolvedProviderAccount {
        ResolvedProviderAccount {
            id: ProviderAccountId::new(provider, ProviderAccountName::new("default").unwrap()),
            secret: ProviderAccountSecret::ApiKey {
                key: TOKEN.into(),
                host: host.map(str::to_owned),
            },
            source,
            identity: AccountIdentity::default(),
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test_case(CopilotHost::Public, PUBLIC_SLUG, None, CredentialSource::Stored, "Copilot (default)"; "public_saved")]
    #[test_case(CopilotHost::Public, PUBLIC_SLUG, None, CredentialSource::Env(PUBLIC_TOKEN_ENV.into()), "Copilot (GH_COPILOT_TOKEN)"; "public_env")]
    #[test_case(CopilotHost::Enterprise(TENANT), ENTERPRISE_SLUG, Some(TENANT), CredentialSource::Stored, "Copilot Enterprise (default)"; "enterprise_saved")]
    fn a_sign_in_for_the_hosts_account_sends_its_token(
        host: CopilotHost<'_>,
        provider: &str,
        saved_host: Option<&str>,
        source: CredentialSource,
        account: &str,
    ) {
        let signed_in = sign_in(
            host,
            &provider_account(provider, saved_host, source.clone()),
            no_env,
        )
        .unwrap();
        assert_eq!(signed_in.token, TOKEN);
        assert_eq!(signed_in.source, source);
        assert_eq!(signed_in.account, account);
    }

    #[test]
    fn an_enterprise_token_from_the_environment_takes_the_host_from_it_too() {
        let source = CredentialSource::Env(ENTERPRISE_TOKEN_ENV.into());
        let read_env = |name: &str| (name == ENTERPRISE_HOST_ENV).then(|| TENANT.to_owned());
        let signed_in = sign_in(
            CopilotHost::Enterprise(TENANT),
            &provider_account(ENTERPRISE_SLUG, None, source),
            read_env,
        )
        .unwrap();
        assert_eq!(
            signed_in.account,
            "Copilot Enterprise (GH_COPILOT_ENTERPRISE_TOKEN)"
        );
    }

    #[test_case(CopilotHost::Enterprise(OTHER_TENANT), ENTERPRISE_SLUG, Some(TENANT); "another_tenant")]
    #[test_case(CopilotHost::Public, PUBLIC_SLUG, Some(TENANT); "legacy_public_sign_in_of_a_tenant")]
    fn a_sign_in_for_another_account_is_refused(
        host: CopilotHost<'_>,
        provider: &str,
        saved_host: Option<&str>,
    ) {
        let error = sign_in(
            host,
            &provider_account(provider, saved_host, CredentialSource::Stored),
            no_env,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(MISMATCH), "{error}");
        assert!(!error.contains(TOKEN), "{error}");
    }
}
