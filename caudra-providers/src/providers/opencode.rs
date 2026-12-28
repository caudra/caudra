use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use caudra_config::limits::{EffectiveLimits, Refusal};
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::StateDir;
use flume::Sender;
use serde_json::Value;

use crate::model::{Model, ModelInfo};
use crate::model_data::{Current, current};
use crate::provider::{BoxFuture, Provider, WireRequest};
use crate::provider_accounts::{ResolvedProviderAccount, api_key_provider_account, check_provider};
use crate::providers::catalog::{
    CatalogData, EndpointType, OPENCODE_FAMILY_SLUGS, catalog_provider, catalog_refuses,
    catalog_request, config_error, free_fallback_allowed, model_meta, send_catalog_request,
};
use crate::providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use crate::{AgentError, CacheKey, Message, ProviderEvent, RequestOptions, StreamResponse};

use super::{ResolvedAuth, with_prefix};

pub(crate) const ZEN_SLUG: &str = "opencode";

static CATALOG_CHAT_CONFIG: OpenAiCompatConfig = OpenAiCompatConfig {
    slug: ZEN_SLUG,
    base_url: "",
    max_tokens_field: "max_tokens",
    include_stream_usage: true,
    provider_name: "Opencode (Catalog)",
};

pub struct Opencode {
    chat_compat: OpenAiCompatProvider,
    auth: Option<Arc<Mutex<ResolvedAuth>>>,
    /// The provider account's key for Zen itself. Every other catalog provider a model
    /// routes to signs with its own.
    zen_key: Option<String>,
    system_prefix: Option<String>,
    data: Arc<Current>,
}

/// Where a `sub/model` id sends: the model as its catalog provider names it,
/// the protocol that provider speaks, and the key it takes.
struct Route {
    model: Model,
    api_format: EndpointType,
    auth: ResolvedAuth,
}

/// The model that answers a request to `model`, which OpenCode may hand on to
/// another provider of the catalog.
pub(crate) fn answering(model: &Model) -> Cow<'_, Model> {
    let handed_on = model
        .manifest
        .filter(|manifest| manifest.slug == ZEN_SLUG)
        .and_then(|_| model.id.split_once('/'))
        .and_then(|(provider, id)| {
            let meta = model_meta(provider, id)?;
            Some(Model::from_catalog(provider, id, meta))
        });
    handed_on.map_or(Cow::Borrowed(model), Cow::Owned)
}

/// Another catalog provider signs with an account of its own that `limits`
/// allow.
fn route(
    catalog: &CatalogData,
    model: &Model,
    auth_override: Option<&Arc<Mutex<ResolvedAuth>>>,
    zen_key: Option<&str>,
    limits: Option<&EffectiveLimits>,
) -> Result<Route, AgentError> {
    let (sub_provider, actual_id) = model.id.split_once('/').unwrap_or((ZEN_SLUG, &model.id));
    let (meta, provider_data) = catalog.lookup(sub_provider, actual_id)?;
    let auth = match auth_override {
        Some(auth) if OPENCODE_FAMILY_SLUGS.contains(&sub_provider) => {
            Some(auth.lock().unwrap().clone())
        }
        None if sub_provider == ZEN_SLUG => provider_data.auth_for_key(zen_key).into_resolved(),
        _ => {
            if let Some(limits) = limits {
                check_provider(sub_provider, limits).map_err(Refusal::from)?;
            }
            let account = api_key_provider_account(sub_provider, limits);
            let key = account
                .as_ref()
                .and_then(ResolvedProviderAccount::optional_api_key);
            provider_data.auth_for_key(key).into_resolved()
        }
    }
    .ok_or_else(|| {
            config_error(format!(
                "authentication required for provider '{sub_provider}', run `caudra auth login {sub_provider}`"
            ))
        })?;
    Ok(Route {
        model: Model {
            id: actual_id.to_string(),
            max_output_tokens: Some(meta.output),
            context_window: meta.context,
            ..model.clone()
        },
        api_format: provider_data.api_format,
        auth,
    })
}

impl Opencode {
    pub fn new(
        provider_account: &ResolvedProviderAccount,
        timeouts: super::Timeouts,
    ) -> Result<Self, AgentError> {
        Self::with_catalog(provider_account, timeouts, current())
    }

    pub(crate) fn with_catalog(
        provider_account: &ResolvedProviderAccount,
        timeouts: super::Timeouts,
        data: Arc<Current>,
    ) -> Result<Self, AgentError> {
        Ok(Self {
            data,
            chat_compat: OpenAiCompatProvider::new(&CATALOG_CHAT_CONFIG, timeouts),
            auth: None,
            zen_key: provider_account.optional_api_key().map(str::to_owned),
            system_prefix: None,
        })
    }

    pub(crate) fn with_auth(
        auth: Arc<Mutex<ResolvedAuth>>,
        timeouts: super::Timeouts,
        data: Arc<Current>,
    ) -> Self {
        Self {
            data,
            chat_compat: OpenAiCompatProvider::new(&CATALOG_CHAT_CONFIG, timeouts),
            auth: Some(auth),
            zen_key: None,
            system_prefix: None,
        }
    }

    pub(crate) fn with_system_prefix(mut self, prefix: Option<String>) -> Self {
        self.system_prefix = prefix;
        self
    }

    async fn do_list_models(&self) -> Result<Vec<ModelInfo>, AgentError> {
        let data = catalog_provider(ZEN_SLUG);
        smol::unblock(move || {
            let state = StateDir::resolve().map_err(|error| config_error(error.to_string()))?;
            Ok(data.map_or_else(Vec::new, |provider| {
                provider.available_models(&state, free_fallback_allowed())
            }))
        })
        .await
    }

    fn lookup(&self, model: &Model, opts: &RequestOptions) -> Result<Route, AgentError> {
        let view = opts.space.as_ref().map(SpaceContext::held);
        route(
            &self.data.catalog,
            model,
            self.auth.as_ref(),
            self.zen_key.as_deref(),
            view.as_deref().map(SpaceView::limits),
        )
    }

    fn request(
        &self,
        route: &Route,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
    ) -> WireRequest {
        let mut buf = String::new();
        let system = with_prefix(&self.system_prefix, system, &mut buf);
        catalog_request(
            &self.chat_compat,
            route.api_format,
            &route.auth,
            &route.model,
            messages,
            system,
            tools,
            opts,
        )
    }
}

impl Provider for Opencode {
    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        opts: RequestOptions,
        _cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let route = self.lookup(model, &opts)?;
            let wire = self.request(&route, messages, system, tools, &opts);
            send_catalog_request(
                &self.chat_compat,
                route.api_format,
                &route.auth,
                &route.model,
                &wire,
                event_tx,
            )
            .await
        })
    }

    /// An unroutable model is left for the send, which says why.
    fn refuses(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        let route = self.lookup(model, opts).ok()?;
        catalog_refuses(route.api_format, model, opts)
    }

    fn wire_request(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        let route = self.lookup(model, opts)?;
        Ok(self.request(&route, messages, system, tools, opts))
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(self.do_list_models())
    }

    fn reload_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_config::spaces::SpaceContext;
    use caudra_storage::provider_accounts::ProviderAccountSelection;
    use serde_json::{from_value, json};
    use test_case::test_case;

    use super::{Opencode, ZEN_SLUG, config_error};
    use crate::model::Model;
    use crate::provider_accounts::registry::test_support::{slot, snapshot};
    use crate::provider_accounts::registry::{ProviderFactory, SlugState, register_pool};
    use crate::provider_accounts::resolved::test_support::{
        api_key_provider_account, keyless_provider_account,
    };
    use crate::providers::{ResolvedAuth, Timeouts};
    use crate::{AgentError, RequestOptions};

    const BASETEN: &str = "baseten";
    const HANDED_ON_SPEC: &str = "opencode/baseten/openai/gpt-oss-120b";
    /// Each account's name is also its key.
    const WORK: &str = "work";
    const SPARE: &str = "spare";

    #[test_case(&[], Some(WORK); "the_first")]
    #[test_case(&["baseten:work"], Some(SPARE); "the_first_allowed_one")]
    #[test_case(&["baseten:*"], None; "none")]
    fn another_provider_signs_with_an_account_the_space_allows(
        blocked: &[&str],
        signs: Option<&str>,
    ) {
        let accounts =
            [WORK, SPARE].map(|name| slot(api_key_provider_account(BASETEN, name, name), false));
        let pool = snapshot(accounts.into(), ProviderAccountSelection::Auto);
        let factory: ProviderFactory = Arc::new(|_, _| Err(config_error(String::new())));
        register_pool(Arc::new(SlugState::fixed(BASETEN, factory, pool)));
        let limits = from_value(json!({"provider_accounts": {"except": blocked}})).unwrap();
        let space = SpaceContext::detached().with_limits("scout", limits);
        let opts = RequestOptions {
            space: Some(space.unwrap()),
            ..RequestOptions::default()
        };
        let account = keyless_provider_account(ZEN_SLUG);
        let opencode = Opencode::new(&account, Timeouts::default()).unwrap();
        let model = Model::from_spec(HANDED_ON_SPEC).unwrap();
        let headers = opencode
            .lookup(&model, &opts)
            .map(|route| route.auth.headers);
        match signs {
            Some(key) => assert_eq!(headers.unwrap(), ResolvedAuth::bearer(key).headers),
            None => assert!(matches!(headers, Err(AgentError::Refused(_)))),
        }
    }
}
