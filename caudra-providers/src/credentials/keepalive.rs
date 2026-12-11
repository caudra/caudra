//! Keeps every stored subscription's OAuth token fresh, not only the credential
//! serving requests. An idle credential otherwise lets its access token expire
//! and its refresh token age out. Processes share each renewal through the
//! credential lock in [`crate::providers::oauth`].

use std::sync::{Arc, Once};
use std::thread;
use std::time::Duration;

use caudra_storage::StateDir;
use caudra_storage::provider_accounts::list_providers_with_accounts;
use tracing::warn;

use super::credential::CredentialSource;
use super::hub::hub_leases;
use super::registry::{SlugState, slug_state};
use crate::model_data::{Current, current};
use crate::providers::Timeouts;

const REFRESH_PASS_INTERVAL: Duration = Duration::from_secs(5 * 60);
const THREAD_NAME: &str = "credential-refresh";

static STARTED: Once = Once::new();

/// Starts the process-wide renewal loop; later calls do nothing.
pub fn start_credential_refresh() {
    STARTED.call_once(|| {
        let spawned = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(|| {
                loop {
                    smol::block_on(refresh_pass());
                    thread::sleep(REFRESH_PASS_INTERVAL);
                }
            });
        if let Err(error) = spawned {
            warn!(%error, "could not start credential token refresh");
        }
    });
}

async fn refresh_pass() {
    let providers = StateDir::resolve()
        .map_err(|error| error.to_string())
        .and_then(|dir| list_providers_with_accounts(&dir).map_err(|error| error.to_string()));
    let mut providers = match providers {
        Ok(providers) => providers,
        Err(error) => {
            warn!(%error, "could not list providers with stored credentials");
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
            Ok(state) => renew_pool(&state, &data).await,
            Err(error) => warn!(%provider, %error, "could not load the credential pool"),
        }
    }
}

async fn renew_pool(state: &SlugState, data: &Arc<Current>) {
    let snapshot = state.snapshot();
    for slot in &snapshot.credentials {
        let Some(credential) = slot.credential.as_ref().filter(|credential| {
            credential.is_oauth()
                && matches!(
                    credential.source,
                    CredentialSource::Stored | CredentialSource::Hub { .. }
                )
        }) else {
            continue;
        };
        let renewed = match state.instance(credential, Timeouts::default(), data) {
            Ok(instance) => instance.renew_auth().await,
            Err(error) => Err(error),
        };
        if let Err(error) = renewed {
            warn!(provider = %state.slug, credential = %slot.name, %error, "credential token refresh failed");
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
    use crate::credentials::credential::{CredentialSecret, ResolvedCredential};
    use crate::credentials::registry::ProviderFactory;
    use crate::credentials::registry::test_support::{slot, snapshot};
    use crate::model::{Model, ModelInfo};
    use crate::provider::{BoxFuture, Provider};
    use crate::types::{CacheKey, Message, ProviderEvent, RequestOptions, StreamResponse};

    const SLUG: &str = "test-keepalive";
    const BROKEN: &str = "broken";
    const RENEWAL_REFUSED: &str = "renewal refused";

    struct Renewals {
        renewed: Mutex<Vec<String>>,
    }

    struct FakeCredential {
        name: String,
        renewals: Arc<Renewals>,
    }

    impl Provider for FakeCredential {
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

    fn credential(
        name: &str,
        secret: CredentialSecret,
        source: CredentialSource,
    ) -> ResolvedCredential {
        ResolvedCredential {
            id: ProviderAccountId::new(SLUG, ProviderAccountName::new(name).unwrap()),
            secret,
            source,
            identity: AccountIdentity::default(),
        }
    }

    fn oauth() -> CredentialSecret {
        CredentialSecret::OAuth(OAuthTokens {
            access: "access".into(),
            refresh: "refresh".into(),
            expires: 0,
            account_id: None,
        })
    }

    fn renewed_by_pass(credentials: Vec<ResolvedCredential>) -> Vec<String> {
        let renewals = Arc::new(Renewals {
            renewed: Mutex::new(Vec::new()),
        });
        let factory_renewals = Arc::clone(&renewals);
        let factory: ProviderFactory = Arc::new(move |credential, _| {
            Ok(Box::new(FakeCredential {
                name: credential.id.name.to_string(),
                renewals: Arc::clone(&factory_renewals),
            }) as Box<dyn Provider>)
        });
        let slots = credentials
            .into_iter()
            .map(|credential| slot(credential, false))
            .collect();
        let state = SlugState::fixed(
            SLUG,
            factory,
            snapshot(slots, ProviderAccountSelection::Auto),
        );
        smol::block_on(renew_pool(&state, &current()));
        renewals.renewed.lock().unwrap().clone()
    }

    #[test]
    fn only_stored_subscriptions_are_renewed() {
        let renewed = renewed_by_pass(vec![
            credential("first", oauth(), CredentialSource::Stored),
            credential("env", oauth(), CredentialSource::Env("TOKEN".into())),
            credential(
                "key",
                CredentialSecret::ApiKey {
                    key: "sk".into(),
                    host: None,
                },
                CredentialSource::Stored,
            ),
            credential("second", oauth(), CredentialSource::Stored),
        ]);
        assert_eq!(renewed, ["first", "second"]);
    }

    #[test]
    fn a_failed_renewal_does_not_stop_the_rest() {
        let renewed = renewed_by_pass(vec![
            credential(BROKEN, oauth(), CredentialSource::Stored),
            credential("after", oauth(), CredentialSource::Stored),
        ]);
        assert_eq!(renewed, [BROKEN, "after"]);
    }
}
