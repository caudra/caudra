//! Keeps every stored subscription's OAuth token fresh, not only the provider account
//! serving requests. An idle provider account otherwise lets its access token expire
//! and its refresh token age out. Processes share each renewal through the
//! credential lock in [`crate::providers::oauth`].

use std::collections::HashSet;
use std::sync::{Arc, Once};
use std::thread;
use std::time::Duration;

use caudra_storage::StateDir;
use caudra_storage::provider_accounts::list_providers_with_accounts;
use tracing::warn;

use super::hub::hub_leases;
use super::registry::{SlugState, slug_state};
use super::resolved::CredentialSource;
use crate::model_data::{Current, current};
use crate::providers::Timeouts;

const REFRESH_PASS_INTERVAL: Duration = Duration::from_secs(5 * 60);
const THREAD_NAME: &str = "account-refresh";

static STARTED: Once = Once::new();

/// Starts the process-wide renewal loop; later calls do nothing.
pub fn start_provider_account_refresh() {
    STARTED.call_once(|| {
        let spawned = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(|| {
                let mut reported = HashSet::new();
                loop {
                    smol::block_on(refresh_pass(&mut reported));
                    thread::sleep(REFRESH_PASS_INTERVAL);
                }
            });
        if let Err(error) = spawned {
            warn!(%error, "could not start provider account token refresh");
        }
    });
}

/// A login that no longer renews, by provider, account name, and when it
/// ended, so a later login that ends is reported again.
type EndedLogin = (String, String, Option<u64>);

async fn refresh_pass(reported: &mut HashSet<EndedLogin>) {
    let providers = StateDir::resolve()
        .map_err(|error| error.to_string())
        .and_then(|dir| list_providers_with_accounts(&dir).map_err(|error| error.to_string()));
    let mut providers = match providers {
        Ok(providers) => providers,
        Err(error) => {
            warn!(%error, "could not list providers with stored provider accounts");
            return;
        }
    };
    for assignment in hub_leases().map_or_else(Vec::new, |lender| lender.assigned()) {
        if !providers.contains(&assignment.provider) {
            providers.push(assignment.provider);
        }
    }
    let data = current();
    for provider in providers {
        match slug_state(&provider) {
            Ok(state) => renew_pool(&state, &data, reported).await,
            Err(error) => warn!(%provider, %error, "could not load the provider account pool"),
        }
    }
}

async fn renew_pool(state: &SlugState, data: &Arc<Current>, reported: &mut HashSet<EndedLogin>) {
    let snapshot = state.snapshot();
    for slot in &snapshot.provider_accounts {
        let Some(provider_account) = slot.provider_account.as_ref().filter(|provider_account| {
            provider_account.is_oauth()
                && matches!(
                    provider_account.source,
                    CredentialSource::Stored | CredentialSource::Hub { .. }
                )
        }) else {
            continue;
        };
        if let Some(tokens) = provider_account
            .oauth_tokens()
            .filter(|tokens| tokens.refresh_ended())
        {
            let ended = (
                state.slug.clone(),
                slot.name.to_string(),
                tokens.refresh_expires,
            );
            if reported.insert(ended) {
                warn!(provider = %state.slug, provider_account = %slot.name, "provider account login ended; it needs a new sign-in");
            }
            continue;
        }
        let renewed = match state.instance(provider_account, Timeouts::default(), data) {
            Ok(instance) => instance.renew_auth().await,
            Err(error) => Err(error),
        };
        if let Err(error) = renewed {
            warn!(provider = %state.slug, provider_account = %slot.name, %error, "provider account token refresh failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use caudra_storage::auth::OAuthTokens;
    use caudra_storage::provider_accounts::{
        AccountIdentity, ProviderAccountId, ProviderAccountName, ProviderAccountSelection,
    };
    use flume::Sender;
    use serde_json::Value;

    use super::*;
    use crate::AgentError;
    use crate::model::{Model, ModelInfo};
    use crate::provider::{BoxFuture, Provider};
    use crate::provider_accounts::registry::ProviderFactory;
    use crate::provider_accounts::registry::test_support::{slot, snapshot};
    use crate::provider_accounts::resolved::{ProviderAccountSecret, ResolvedProviderAccount};
    use crate::types::{CacheKey, Message, ProviderEvent, RequestOptions, StreamResponse};

    const SLUG: &str = "test-keepalive";
    const BROKEN: &str = "broken";
    const RENEWAL_REFUSED: &str = "renewal refused";

    struct Renewals {
        renewed: Mutex<Vec<String>>,
    }

    struct FakeProviderAccount {
        name: String,
        renewals: Arc<Renewals>,
    }

    impl Provider for FakeProviderAccount {
        fn stream_message<'a>(
            &'a self,
            _model: &'a Model,
            _messages: &'a [Message],
            _system: &'a str,
            _tools: &'a Value,
            _event_tx: &'a Sender<ProviderEvent>,
            _opts: RequestOptions,
            _cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async { Ok(StreamResponse::default()) })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn renew_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
            Box::pin(async {
                self.renewals
                    .renewed
                    .lock()
                    .unwrap()
                    .push(self.name.clone());
                if self.name == BROKEN {
                    return Err(AgentError::Config {
                        message: RENEWAL_REFUSED.into(),
                    });
                }
                Ok(())
            })
        }
    }

    fn provider_account(
        name: &str,
        secret: ProviderAccountSecret,
        source: CredentialSource,
    ) -> ResolvedProviderAccount {
        ResolvedProviderAccount {
            id: ProviderAccountId::new(SLUG, ProviderAccountName::new(name).unwrap()),
            secret,
            source,
            identity: AccountIdentity::default(),
        }
    }

    fn oauth() -> ProviderAccountSecret {
        oauth_until(None)
    }

    fn oauth_until(refresh_expires: Option<u64>) -> ProviderAccountSecret {
        ProviderAccountSecret::OAuth(OAuthTokens {
            access: "access".into(),
            refresh: "refresh".into(),
            expires: 0,
            refresh_expires,
            account_id: None,
        })
    }

    fn renewed_by_pass(credentials: Vec<ResolvedProviderAccount>) -> Vec<String> {
        let renewals = Arc::new(Renewals {
            renewed: Mutex::new(Vec::new()),
        });
        let factory_renewals = Arc::clone(&renewals);
        let factory: ProviderFactory = Arc::new(move |provider_account, _| {
            Ok(Box::new(FakeProviderAccount {
                name: provider_account.id.name.to_string(),
                renewals: Arc::clone(&factory_renewals),
            }) as Box<dyn Provider>)
        });
        let slots = credentials
            .into_iter()
            .map(|provider_account| slot(provider_account, false))
            .collect();
        let state = SlugState::fixed(
            SLUG,
            factory,
            snapshot(slots, ProviderAccountSelection::Auto),
        );
        smol::block_on(renew_pool(&state, &current(), &mut HashSet::new()));
        renewals.renewed.lock().unwrap().clone()
    }

    #[test]
    fn only_stored_subscriptions_are_renewed() {
        let renewed = renewed_by_pass(vec![
            provider_account("first", oauth(), CredentialSource::Stored),
            provider_account("env", oauth(), CredentialSource::Env("TOKEN".into())),
            provider_account(
                "key",
                ProviderAccountSecret::ApiKey {
                    key: "sk".into(),
                    host: None,
                },
                CredentialSource::Stored,
            ),
            provider_account("second", oauth(), CredentialSource::Stored),
        ]);
        assert_eq!(renewed, ["first", "second"]);
    }

    #[test]
    fn a_login_that_ended_is_not_renewed() {
        let renewed = renewed_by_pass(vec![
            provider_account("ended", oauth_until(Some(0)), CredentialSource::Stored),
            provider_account(
                "ending",
                oauth_until(Some(u64::MAX)),
                CredentialSource::Stored,
            ),
        ]);
        assert_eq!(renewed, ["ending"]);
    }

    #[test]
    fn a_failed_renewal_does_not_stop_the_rest() {
        let renewed = renewed_by_pass(vec![
            provider_account(BROKEN, oauth(), CredentialSource::Stored),
            provider_account("after", oauth(), CredentialSource::Stored),
        ]);
        assert_eq!(renewed, [BROKEN, "after"]);
    }
}
