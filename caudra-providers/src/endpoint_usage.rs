//! Which provider a named model endpoint's spend counts under, so usage
//! views list the endpoint beneath that provider and add it to its total.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use caudra_config::decisions::{DecisionPreset, DecisionProtocol};
use caudra_config::embeddings::EmbeddingPreset;
use caudra_config::images::ImageBackendPreset;
use caudra_config::providers::{ProvidersConfig, builtin_provider, resolve_base_url};
use caudra_storage::endpoint_usage::UsageClass;
use caudra_storage::provider_accounts::{HistoryMoved, rename_provider_account_history};
use caudra_storage::{StateDir, StorageError};
use tracing::warn;
use url::Url;

use crate::provider::provider_known;
use crate::provider_accounts::hub::lent_endpoints;
use crate::provider_rename::renamed_provider;

/// The endpoints and the unknown `usage_provider` each names already warned
/// about, since every turn and usage report looks the provider up again.
static UNKNOWN_USAGE_PROVIDERS: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());

/// What this machine knows of one endpoint that decides its provider.
#[derive(Debug, Default)]
pub struct EndpointOwnership {
    /// Its `usage_provider`, as written.
    pub explicit: Option<String>,
    /// The provider of the preset at its address.
    pub preset: Option<&'static str>,
    pub base_url: Option<String>,
}

impl EndpointOwnership {
    /// The `class` endpoint `name` of `config`, else the one the hub lends
    /// under that name, which carries no `usage_provider`. `None` for an
    /// endpoint neither has.
    pub fn of(config: &ProvidersConfig, class: UsageClass, name: &str) -> Option<Self> {
        match class {
            UsageClass::Decisions => config
                .decisions
                .get(name)
                .map(|def| Self {
                    explicit: def.usage_provider.clone(),
                    preset: decision_provider(&def.protocol, &def.base_url),
                    base_url: Some(def.base_url.clone()),
                })
                .or_else(|| {
                    let lent = lent_endpoints().decisions;
                    let endpoint = &lent
                        .iter()
                        .find(|lent| lent.endpoint.name == name)?
                        .endpoint;
                    let base_url = endpoint.base_url.to_string();
                    Some(Self {
                        explicit: None,
                        preset: decision_provider(&endpoint.protocol, &base_url),
                        base_url: Some(base_url),
                    })
                }),
            UsageClass::Embeddings => config
                .embeddings
                .get(name)
                .map(|def| Self {
                    explicit: def.usage_provider.clone(),
                    preset: EmbeddingPreset::serving(def.protocol, &def.base_url)
                        .and_then(|preset| preset.usage_provider),
                    base_url: Some(def.base_url.clone()),
                })
                .or_else(|| {
                    let lent = lent_endpoints().embeddings;
                    let endpoint = &lent
                        .iter()
                        .find(|lent| lent.endpoint.name == name)?
                        .endpoint;
                    let base_url = endpoint.base_url.to_string();
                    Some(Self {
                        explicit: None,
                        preset: EmbeddingPreset::serving(endpoint.protocol, &base_url)
                            .and_then(|preset| preset.usage_provider),
                        base_url: Some(base_url),
                    })
                }),
            UsageClass::Images => config
                .images
                .get(name)
                .map(|def| Self {
                    explicit: def.usage_provider.clone(),
                    preset: ImageBackendPreset::serving(def.wire, &def.base_url)
                        .and_then(ImageBackendPreset::usage_provider),
                    base_url: Some(def.base_url.clone()),
                })
                .or_else(|| {
                    ImageBackendPreset::find(name).map(|backend| Self {
                        preset: backend.usage_provider(),
                        ..Self::default()
                    })
                }),
        }
    }

    /// The provider this endpoint's spend counts under without its
    /// `usage_provider`: the preset's, else one of `config`'s whose base
    /// URL has the same host and port.
    pub fn inferred(&self, config: &ProvidersConfig) -> Option<String> {
        self.preset
            .map(str::to_owned)
            .or_else(|| same_address(config, self.base_url.as_deref()?))
    }
}

/// The provider whose usage the spend of the `class` endpoint `name`
/// counts under: its `usage_provider`, followed through a provider rename,
/// else what [`EndpointOwnership::inferred`] finds. `None` for an endpoint
/// this machine no longer has, or whose `usage_provider` names no provider,
/// which logs a warning once per process.
pub fn endpoint_usage_provider(
    config: &ProvidersConfig,
    class: UsageClass,
    name: &str,
) -> Option<String> {
    let ownership = EndpointOwnership::of(config, class, name)?;
    match &ownership.explicit {
        Some(provider) if provider_known(provider, config) => Some(provider.clone()),
        Some(provider) if let Some(renamed) = renamed_provider(provider) => Some(renamed),
        Some(provider) => {
            let endpoint = class.usage_provider(name);
            if UNKNOWN_USAGE_PROVIDERS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert((endpoint.clone(), provider.clone()))
            {
                warn!(
                    %endpoint,
                    provider,
                    "usage_provider names no provider, so the endpoint's usage counts under none"
                );
            }
            None
        }
        None => ownership.inferred(config),
    }
}

/// Moves the history recorded under `provider`'s account `from` to `to`,
/// with the account's spend on each endpoint counted under `provider`.
pub fn rename_account_history(
    dir: &StateDir,
    provider: &str,
    from: &str,
    to: &str,
) -> Result<HistoryMoved, StorageError> {
    let config = ProvidersConfig::load();
    rename_provider_account_history(dir, provider, from, to, &|class, name| {
        endpoint_usage_provider(&config, class, name)
    })
}

fn decision_provider(protocol: &DecisionProtocol, base_url: &str) -> Option<&'static str> {
    DecisionPreset::serving(protocol, base_url).and_then(|preset| preset.usage_provider)
}

/// A provider of `config` whose base URL has `base_url`'s host and port,
/// one of its own before a built-in's, each kind by slug.
fn same_address(config: &ProvidersConfig, base_url: &str) -> Option<String> {
    let address = host_and_port(base_url)?;
    let mut slugs: Vec<&String> = config.providers.keys().collect();
    slugs.sort_by_key(|slug| (builtin_provider(slug).is_some(), *slug));
    slugs
        .into_iter()
        .find(|slug| {
            resolve_base_url(slug, config.get(slug))
                .and_then(|url| host_and_port(&url))
                .is_some_and(|other| other == address)
        })
        .cloned()
}

fn host_and_port(base_url: &str) -> Option<(String, u16)> {
    let url = Url::parse(base_url.trim()).ok()?;
    Some((url.host_str()?.to_owned(), url.port_or_known_default()?))
}

#[cfg(test)]
mod tests {
    use caudra_config::decisions::DecisionEndpointDef;
    use caudra_config::providers::ProviderDef;
    use test_case::test_case;

    use super::*;
    use crate::provider::usage_model_name;

    const ENDPOINT: &str = "ninfer";
    const PROVIDER: &str = "ninfer-4090";
    const LOCAL_URL: &str = "http://127.0.0.1:8080/v1";
    const OPENAI_URL: &str = "https://api.openai.com/v1";
    const BUILT_IN_AT_LOCAL: &str = "llama-cpp";

    fn config(endpoint_url: &str, usage_provider: Option<&str>) -> ProvidersConfig {
        let mut config = ProvidersConfig::default();
        for slug in [PROVIDER, BUILT_IN_AT_LOCAL] {
            config.upsert(
                slug.to_owned(),
                ProviderDef {
                    base_url: Some(LOCAL_URL.to_owned()),
                    ..ProviderDef::default()
                },
            );
        }
        config.decisions.insert(
            ENDPOINT.to_owned(),
            DecisionEndpointDef {
                protocol: DecisionProtocol::OpenAI,
                base_url: endpoint_url.to_owned(),
                model: None,
                api_key_env: None,
                api_key: None,
                allow_http: Some(true),
                images: None,
                usage_provider: usage_provider.map(str::to_owned),
            },
        );
        config
    }

    #[test_case(LOCAL_URL, Some("openai"), Some("openai") ; "explicit_wins")]
    #[test_case(LOCAL_URL, Some("nowhere"), None ; "unknown_explicit_counts_under_none")]
    #[test_case(OPENAI_URL, None, Some("openai") ; "preset")]
    #[test_case("http://127.0.0.1:8080/other/", None, Some(PROVIDER) ; "same_host_and_port_own_before_built_in")]
    #[test_case("http://127.0.0.1:9090/v1", None, None ; "other_port")]
    #[test_case("http://100.64.0.2:8080/v1", None, None ; "other_host")]
    fn an_endpoint_counts_under_its_provider(
        endpoint_url: &str,
        usage_provider: Option<&str>,
        expected: Option<&str>,
    ) {
        let config = config(endpoint_url, usage_provider);
        assert_eq!(
            endpoint_usage_provider(&config, UsageClass::Decisions, ENDPOINT).as_deref(),
            expected
        );
    }

    #[test_case(UsageClass::Images, "chatgpt", Some("openai") ; "subscription_image_backend")]
    #[test_case(UsageClass::Images, "bfl", None ; "image_backend_with_its_own_key")]
    #[test_case(UsageClass::Decisions, "gone", None ; "removed_endpoint")]
    #[test_case(UsageClass::Embeddings, ENDPOINT, None ; "other_class")]
    fn endpoints_without_a_definition_here(class: UsageClass, name: &str, expected: Option<&str>) {
        let config = config(LOCAL_URL, None);
        assert_eq!(
            endpoint_usage_provider(&config, class, name).as_deref(),
            expected
        );
    }

    #[test_case("decisions:ninfer/decision-1", "ninfer (decision model) · decision-1" ; "endpoint_model")]
    #[test_case("anthropic/claude-opus-4", "anthropic/claude-opus-4" ; "provider_model")]
    fn endpoint_models_are_named_after_their_endpoint(label: &str, name: &str) {
        assert_eq!(usage_model_name(label), name);
    }
}
