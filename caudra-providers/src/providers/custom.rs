use std::collections::HashSet;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};

use flume::Sender;
use serde_json::Value;

use caudra_config::providers::{
    ModelFields, ModelPurpose, Protocol, ProviderDef, ProvidersConfig, resolve_base_url,
    resolve_protocol,
};

use super::ResolvedAuth;
use super::openai::responses::{self, RESPONSES_PATH};
use super::openai_compat::{
    CHAT_COMPLETIONS_PATH, OpenAiCompatConfig, OpenAiCompatProvider, apply_output_controls,
};
use super::serves_endpoint;
use crate::manifest::ManifestRegistry;
use crate::model::{
    Billing, FastPricing, Model, ModelFacts, ModelFamily, ModelPricing, ThinkingSupport,
};
use crate::provider::{BoxFuture, Provider, ProviderKind, WireRequest, provider_for_slug};
use crate::provider_accounts::ResolvedProviderAccount;
use crate::provider_rename::renamed_provider;
use crate::providers::Timeouts;
use crate::{
    AgentError, CacheKey, Message, ProviderEvent, RequestOptions, StreamResponse, ThinkingConfig,
};

static CUSTOM_OPENAI_CONFIG: OpenAiCompatConfig = OpenAiCompatConfig {
    // Custom providers resolve their own base URL (including any override) from
    // config, so the compat-layer fallback slug is unused here.
    slug: "",
    base_url: "",
    max_tokens_field: "max_tokens",
    include_stream_usage: true,
    provider_name: "custom",
};

fn protocol_kind(protocol: Protocol) -> ProviderKind {
    match protocol {
        Protocol::Openai | Protocol::OpenaiResponses => ProviderKind::OpenAi,
        Protocol::Anthropic => ProviderKind::Anthropic,
        Protocol::Google => ProviderKind::Google,
    }
}

/// Builtins win their slug in `from_spec`/`create`, so every custom path skips
/// them. Key off the manifest (every builtin), not `builtin_provider`, which
/// omits the `opencode` slugs and would let them shadow the builtin.
fn is_builtin_slug(slug: &str) -> bool {
    ManifestRegistry::get(slug).is_some()
}

/// Whether a built-in or dynamic provider answers to `slug`, so a
/// `providers.toml` table of that slug changes it rather than defining a
/// custom one.
pub(crate) fn answers_itself(slug: &str) -> bool {
    is_builtin_slug(slug)
        || ProviderKind::from_str(slug).is_ok()
        || super::dynamic::display_name(slug).is_some()
}

/// `slug`'s entry in `config` when it is a custom provider of this
/// machine's own: one no built-in, dynamic, or hub-defined provider answers
/// to, with a protocol and a base URL.
pub(crate) fn own_definition<'a>(
    slug: &str,
    config: &'a ProvidersConfig,
) -> Option<&'a ProviderDef> {
    if answers_itself(slug) || config.is_hub_defined(slug) {
        return None;
    }
    config
        .get(slug)
        .filter(|definition| definition.protocol.is_some() && definition.base_url.is_some())
}

pub fn base_kind(slug: &str) -> Option<ProviderKind> {
    let config = ProvidersConfig::load();
    Some(protocol_kind(config.get(slug)?.protocol?))
}

/// An endpoint that needs no key gets no `authorization` header at all. A
/// provider the managing hub defined sends only to the base URL the hub
/// gave, never to a `<SLUG>_BASE_URL` override.
pub fn create(
    slug: &str,
    provider_account: &ResolvedProviderAccount,
    timeouts: Timeouts,
) -> Result<Box<dyn Provider>, AgentError> {
    let (kind, slug) = base_kind(slug)
        .map(|kind| (kind, slug.to_owned()))
        .or_else(|| {
            let renamed = renamed_provider(slug)?;
            Some((base_kind(&renamed)?, renamed))
        })
        .ok_or_else(|| AgentError::Config {
            message: format!("unknown custom provider '{slug}'"),
        })?;
    let slug = slug.as_str();
    let config = ProvidersConfig::load();
    let def = config.get(slug);
    let base_url = if config.is_hub_defined(slug) {
        def.and_then(|def| def.base_url.clone())
    } else {
        resolve_base_url(slug, def)
    };
    let auth = Arc::new(Mutex::new(ResolvedAuth {
        base_url,
        headers: provider_account
            .optional_api_key()
            .map(|key| ResolvedAuth::bearer(key).headers)
            .unwrap_or_default(),
    }));
    let protocol = resolve_protocol(slug, def).unwrap_or(Protocol::Openai);

    match kind {
        ProviderKind::Anthropic => Ok(Box::new(super::anthropic::Anthropic::with_auth(
            auth, timeouts,
        ))),
        ProviderKind::OpenAi => Ok(Box::new(CustomOpenAiProvider {
            compat: OpenAiCompatProvider::new(&CUSTOM_OPENAI_CONFIG, timeouts),
            auth,
            protocol,
        })),
        ProviderKind::Google => Ok(Box::new(super::google::Google::with_auth(auth, timeouts))),
        _ => Err(AgentError::Config {
            message: format!(
                "unsupported protocol for custom provider '{slug}', only openai/anthropic/google are supported"
            ),
        }),
    }
}

pub fn lookup_model(slug: &str, model_id: &str) -> Option<Model> {
    if is_builtin_slug(slug) {
        return None;
    }
    let config = ProvidersConfig::load();
    let def = config.get(slug)?;
    let kind = protocol_kind(def.protocol?);
    Some(model_from_def(def, kind, slug, model_id))
}

/// What `providers.toml` declares for one model of `slug`, which for a
/// built-in only ever moves its limits, see `Model::apply_declared`.
pub(crate) fn declared_limits(slug: &str, model_id: &str) -> ModelFields {
    ProvidersConfig::load()
        .get(slug)
        .map(|def| def.model_settings(model_id))
        .unwrap_or_default()
}

/// Model ids this provider declares for `purpose` in `providers.toml`, the one
/// that wins the slot first.
pub fn declared_purpose(slug: &str, purpose: ModelPurpose) -> Vec<String> {
    ProvidersConfig::load()
        .get(slug)
        .and_then(|def| def.purposes.get(&purpose))
        .map(|models| models.iter().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Facts declared in `providers.toml`. Each lane is declaration-ordered, so its
/// first matching prefix determines whether the model is that lane's default;
/// the more specific match wins when Fast and Best overlap.
pub fn facts_for_model(slug: &str, model_id: &str) -> Option<ModelFacts> {
    let config = ProvidersConfig::load();
    let def = config.get(slug)?;
    facts_from_def(def, model_id)
}

fn facts_from_def(def: &ProviderDef, model_id: &str) -> Option<ModelFacts> {
    ModelPurpose::CLASSES
        .into_iter()
        .filter_map(|purpose| {
            def.purposes.get(&purpose).and_then(|models| {
                models
                    .iter()
                    .enumerate()
                    .find(|(_, prefix)| model_id.starts_with(prefix))
                    .map(|(index, prefix)| {
                        (
                            prefix.len(),
                            ModelFacts {
                                small: purpose == ModelPurpose::Fast,
                                default: index == 0,
                            },
                        )
                    })
            })
        })
        .max_by_key(|(prefix_len, _)| *prefix_len)
        .map(|(_, facts)| facts)
}

/// A `providers.toml` entry whose id matches no live model silently voids every
/// setting on it, which reads as caudra ignoring the config. Say so once per
/// id: `model_from_def` runs per request, and provider defaults are the fix.
fn warn_unmatched_model_id(def: &ProviderDef, slug: &str, model_id: &str) {
    if def.models.is_empty() || def.declares(model_id) {
        return;
    }
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let mut seen = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !seen.insert(format!("{slug}/{model_id}")) {
        return;
    }
    let declared: Vec<&str> = def.models.iter().map(|m| m.id.as_str()).collect();
    tracing::warn!(
        provider = %slug,
        model = %model_id,
        declared = ?declared,
        "no providers.toml entry for this model; its settings are ignored. \
         Use [{slug}.model_defaults] for settings that apply to every model"
    );
}

/// Build a model from an already-loaded provider definition so declared settings
/// and id lookup can share one `providers.toml` read instead of loading twice.
fn model_from_def(def: &ProviderDef, kind: ProviderKind, slug: &str, model_id: &str) -> Model {
    warn_unmatched_model_id(def, slug, model_id);
    let declared = def.model_settings(model_id);
    let discovered = crate::model_registry::discovered(slug, model_id);
    let discovered = discovered.as_ref();
    let max_output_tokens = declared
        .max_output_tokens
        .or_else(|| discovered.and_then(|d| d.max_output_tokens))
        .or_else(|| kind.fallback_max_output());
    let context_window = declared
        .context_window
        .or_else(|| discovered.and_then(|d| d.context_window))
        .unwrap_or_else(|| kind.fallback_context_window());
    let supports_tool_examples_override = declared.supports_tool_examples;
    let reasoning_options = declared.reasoning_options.clone().unwrap_or_default();
    // An OpenAI-shaped endpoint is sent a level only when the model declares
    // its ladder (see `apply_declared_effort`), so without one it offers no
    // setting and reports none, rather than claiming a level it never sends.
    let manifest_thinking = match kind {
        ProviderKind::OpenAi => Some(!reasoning_options.is_empty()),
        _ => ManifestRegistry::get(&kind.to_string()).map(|m| m.supports_thinking),
    };
    let thinking_override = ThinkingSupport::from_flags(
        declared.supports_thinking.or(manifest_thinking),
        declared.requires_thinking.unwrap_or(false),
    );
    let supports_vision_override = declared.supports_vision;
    let supports_cache_breakpoints_override = declared.supports_cache_breakpoints;
    let encodes_documents = matches!(
        resolve_protocol(slug, Some(def)),
        Some(Protocol::Anthropic | Protocol::OpenaiResponses)
    );
    let supports_pdf = encodes_documents && declared.supports_pdf == Some(true);
    let pricing = Some(&declared)
        .filter(|m| m.has_pricing())
        .map(|m| ModelPricing {
            input: m.pricing_input.unwrap_or(0.0),
            output: m.pricing_output.unwrap_or(0.0),
            cache_write: m.pricing_cache_write.unwrap_or(0.0),
            cache_read: m.pricing_cache_read.unwrap_or(0.0),
            fast: Some(m).filter(|d| d.has_fast_pricing()).map(|d| {
                FastPricing::derived(
                    d.pricing_fast_input.unwrap_or(0.0),
                    d.pricing_fast_output.unwrap_or(0.0),
                )
            }),
            tiers: ModelPricing::UNTIERED,
        })
        .unwrap_or_default();
    Model {
        model_revision: crate::model_data::current().revision,
        manifest: ManifestRegistry::get(&kind.to_string()),
        entry: None,
        id: model_id.to_string(),
        provider: Arc::from(slug),
        // `kind` is the wire protocol, never the weights: an OpenAI-shaped
        // endpoint serves whatever the operator loaded. Windows and thinking
        // defaults above are transport concerns and may follow it; lineage may
        // not, so capabilities come from config or stay off.
        family: ModelFamily::Generic,
        supports_tool_examples_override,
        thinking_override,
        supports_vision_override,
        supports_cache_breakpoints_override,
        supports_pdf,
        pricing,
        dated_rates: None,
        discovered_free: false,
        catalog_free: false,
        max_output_tokens,
        context_window,
        window_excludes_output: false,
        reasoning_options,
        thinking_fields: None,
        billing: Billing::default(),
    }
}

/// `reasoning_effort`, not Anthropic's `thinking`: a strict OpenAI-compatible
/// server 400s on an unknown top-level key.
///
/// A model that declares no reasoning options gets neither key. These endpoints
/// reject an unrecognized level outright instead of falling back to a default,
/// and with nothing declared there is no ladder to snap the level onto, so
/// `ThinkingConfig::resolve` would pass it through verbatim. Declaring
/// `reasoning_options` in `providers.toml` is the opt-in.
fn apply_declared_effort(thinking: &ThinkingConfig, body: &mut Value, model: &Model) {
    if !model.reasoning_options().is_empty() {
        thinking.apply_reasoning_effort(body, model);
    }
}

fn build_responses_body(
    model: &Model,
    messages: &[Message],
    system: &str,
    tools: &Value,
    opts: &RequestOptions,
    cache_key: Option<&CacheKey>,
) -> Value {
    let mut body = responses::build_body(model, messages, system, tools);
    if model.supports_cache_breakpoints() {
        responses::apply_system_breakpoint(&mut body);
    }
    responses::apply_responses_reasoning(&mut body, &opts.thinking, model);
    if let Some(max_output_tokens) = model.max_output_tokens {
        body["max_output_tokens"] = Value::from(max_output_tokens);
    }
    responses::apply_prompt_cache_key(&mut body, cache_key);
    responses::apply_output_controls(&mut body, opts);
    body
}

fn build_chat_body(
    compat: &OpenAiCompatProvider,
    model: &Model,
    messages: &[Message],
    system: &str,
    tools: &Value,
    opts: &RequestOptions,
    cache_key: Option<&CacheKey>,
) -> Value {
    let mut body = compat.build_body(model, messages, system, tools);
    apply_declared_effort(&opts.thinking, &mut body, model);
    responses::apply_prompt_cache_key(&mut body, cache_key);
    apply_output_controls(&mut body, opts);
    body
}

/// Specs declared statically in `providers.toml` (no HTTP).
pub fn declared_model_specs() -> Vec<String> {
    declared_specs_from(&ProvidersConfig::load())
}

fn declared_specs_from(config: &ProvidersConfig) -> Vec<String> {
    let mut specs = Vec::new();
    for (slug, def) in &config.providers {
        if is_builtin_slug(slug) {
            continue;
        }
        if resolve_protocol(slug, Some(def)).is_none() {
            continue;
        }
        for m in &def.models {
            specs.push(format!("{slug}/{}", m.id));
        }
    }
    specs
}

/// The first spec a run may open on when no built-in provider is signed in.
/// Custom providers go by slug, and one `has_provider_account` refuses is skipped. In
/// each, its own `default_model` comes first, then its `[[models]]` in file
/// order, then the ids `discovered` lists for it, with those its `best`
/// purpose names moved ahead in that purpose's order. The first that `allows`
/// accepts wins.
pub(crate) fn fallback_spec(
    config: &ProvidersConfig,
    discovered: impl Fn(&str) -> Vec<String>,
    has_provider_account: impl Fn(&str) -> bool,
    allows: impl Fn(&str) -> bool,
) -> Option<String> {
    let mut providers: Vec<(&String, &ProviderDef)> = config
        .providers
        .iter()
        .filter(|(slug, def)| !is_builtin_slug(slug) && resolve_protocol(slug, Some(def)).is_some())
        .collect();
    providers.sort_unstable_by_key(|(slug, _)| *slug);
    providers
        .into_iter()
        .filter(|(slug, _)| has_provider_account(slug))
        .find_map(|(slug, def)| {
            let mut ids: Vec<String> = def.models.iter().map(|model| model.id.clone()).collect();
            for id in discovered(slug) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            if let Some(best) = def.purposes.get(&ModelPurpose::Best) {
                ids.sort_by_key(|id| {
                    best.iter()
                        .position(|prefix| id.starts_with(prefix))
                        .unwrap_or(usize::MAX)
                });
            }
            def.default_model
                .iter()
                .cloned()
                .chain(ids.into_iter().map(|id| format!("{slug}/{id}")))
                .find(|spec| allows(spec))
        })
}

/// Skip definitions handled by [`declared_model_specs`]; only HTTP `/models`
/// goes through here, so an empty `discover_models = false` provider returns
/// nothing and never hits the network.
pub fn discover_models(timeouts: Timeouts) -> Vec<String> {
    let config = ProvidersConfig::load();
    let mut all_specs = Vec::new();
    for slug in config.providers.keys() {
        if is_builtin_slug(slug) {
            continue;
        }
        let def = config.get(slug).unwrap();
        if !def.discover_models {
            continue;
        }
        if resolve_protocol(slug, Some(def)).is_none() {
            continue;
        }
        match provider_for_slug(slug, timeouts) {
            Ok(provider) => {
                let slug_c = slug.clone();
                let result = smol::block_on(provider.list_models());
                match result {
                    Ok(models) => {
                        crate::model_registry::set_known_models(&slug_c, models.clone());
                        for m in models {
                            all_specs.push(format!("{slug_c}/{}", m.id));
                        }
                    }
                    Err(e) => {
                        tracing::warn!(slug, error = %e, "failed to list models for custom provider");
                    }
                }
            }
            Err(e) => {
                tracing::warn!(slug, error = %e, "failed to create custom provider");
            }
        }
    }
    all_specs
}

struct CustomOpenAiProvider {
    compat: OpenAiCompatProvider,
    auth: Arc<Mutex<ResolvedAuth>>,
    protocol: Protocol,
}

impl CustomOpenAiProvider {
    /// What one turn posts with `auth`, for the send and the dry run alike.
    #[allow(clippy::too_many_arguments)]
    fn request(
        &self,
        auth: &ResolvedAuth,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        if self.protocol == Protocol::OpenaiResponses {
            let body = build_responses_body(model, messages, system, tools, opts, cache_key);
            return Ok(WireRequest::post(responses::responses_url(auth)?, body));
        }
        let body = build_chat_body(
            &self.compat,
            model,
            messages,
            system,
            tools,
            opts,
            cache_key,
        );
        Ok(WireRequest::post(self.compat.chat_url(auth), body))
    }
}

impl Provider for CustomOpenAiProvider {
    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        opts: RequestOptions,
        cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let auth = self.auth.lock().unwrap().clone();
            let wire = self.request(&auth, model, messages, system, tools, &opts, cache_key)?;

            if self.protocol == Protocol::OpenaiResponses {
                return responses::do_stream(
                    self.compat.client(),
                    model,
                    &wire,
                    event_tx,
                    &auth,
                    self.compat.stream_timeout(),
                )
                .await;
            }

            self.compat
                .do_stream(model, &[], &wire, event_tx, &auth)
                .await
        })
    }

    fn refuses(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        (self.protocol == Protocol::OpenaiResponses)
            .then(|| responses::refuses(model, opts))
            .flatten()
    }

    fn wire_request(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        let auth = self.auth.lock().unwrap().clone();
        self.request(&auth, model, messages, system, tools, opts, cache_key)
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<crate::model::ModelInfo>, AgentError>> {
        let auth = self.auth.lock().unwrap().clone();
        let path = if self.protocol == Protocol::OpenaiResponses {
            RESPONSES_PATH
        } else {
            CHAT_COMPLETIONS_PATH
        };
        Box::pin(async move {
            self.compat
                .fetch_and_parse_models(&auth, |model| {
                    serves_endpoint(&model["supported_endpoints"], path)
                        .then(|| OpenAiCompatProvider::default_model_parser(model))
                        .flatten()
                })
                .await
        })
    }

    fn reasoning_transport(&self, _model: &Model) -> crate::ReasoningTransport {
        if self.protocol == Protocol::OpenaiResponses {
            crate::ReasoningTransport::OpenAiResponses
        } else {
            crate::ReasoningTransport::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelInfo, ModelMarker};
    use crate::provider::{CONTROL_SCHEMA, CONTROL_SEED, CONTROL_TEMPERATURE};
    use crate::providers::anthropic::Anthropic;
    use crate::providers::test_support::{CREDENTIAL_IN_URL, sent_controls, serve};
    use crate::types::ThinkingConfig;
    use serde_json::json;

    const ANTHROPIC_KEY_LEAKED: &str =
        "an OpenAI-compatible body must never carry Anthropic's `thinking` key";
    const CACHE_KEY: &str = "session/task";
    const SYSTEM_PROMPT: &str = "You are a careful engineer.";
    const TEST_BASE_URL: &str = "http://localhost:8000/v1";
    const TEST_API_KEY: &str = "custom-api-key";
    const STATUS_OK: u16 = 200;
    const CHAT_ID: &str = "muse-chat";
    const UNLABELLED_ID: &str = "muse-unlabelled";
    const COMPLETIONS_ID: &str = "completions-only";
    const RESPONSES_ID: &str = "responses-only";
    const MESSAGES_ID: &str = "messages-only";

    fn dry_run(
        protocol: Protocol,
        model: &Model,
        messages: &[Message],
        system: &str,
        thinking: ThinkingConfig,
        cache_key: Option<&CacheKey>,
    ) -> WireRequest {
        let provider = CustomOpenAiProvider {
            compat: OpenAiCompatProvider::new(&CUSTOM_OPENAI_CONFIG, Timeouts::default()),
            auth: Arc::new(Mutex::new(ResolvedAuth {
                base_url: Some(TEST_BASE_URL.into()),
                ..ResolvedAuth::bearer(TEST_API_KEY)
            })),
            protocol,
        };
        let opts = RequestOptions {
            thinking,
            ..RequestOptions::default()
        };
        provider
            .wire_request(model, messages, system, &Value::Null, &opts, cache_key)
            .unwrap()
    }

    /// The ids a custom provider lists from a server that answers with `models`.
    fn discovered_ids(protocol: Protocol, models: Value) -> Vec<String> {
        let listing = json!({"object": "list", "data": models}).to_string();
        let (base_url, _requests) = serve(STATUS_OK, &listing);
        let auth = |base_url: &str| {
            Arc::new(Mutex::new(ResolvedAuth {
                base_url: Some(base_url.into()),
                ..ResolvedAuth::bearer(TEST_API_KEY)
            }))
        };
        let provider: Box<dyn Provider> = match protocol {
            Protocol::Anthropic => Box::new(Anthropic::with_auth(
                auth(base_url.trim_end_matches("/v1")),
                Timeouts::default(),
            )),
            _ => Box::new(CustomOpenAiProvider {
                compat: OpenAiCompatProvider::new(&CUSTOM_OPENAI_CONFIG, Timeouts::default()),
                auth: auth(&base_url),
                protocol,
            }),
        };
        smol::block_on(provider.list_models())
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect()
    }

    #[test_case::test_case(Protocol::Openai ; "chat_completions")]
    #[test_case::test_case(Protocol::OpenaiResponses ; "responses")]
    #[test_case::test_case(Protocol::Anthropic ; "messages")]
    fn discovery_leaves_out_decision_and_embedding_models(protocol: Protocol) {
        let ids = discovered_ids(
            protocol,
            json!([
                {"id": CHAT_ID, "supported_endpoints": ["/v1/chat/completions", "/v1/responses", "/v1/messages"]},
                {"id": "muse-decision", "max_state_tokens": 65536, "supported_endpoints": ["/v1/decisions"]},
                {"id": "muse-embedding", "embedding_dimensions": 4096, "matryoshka_dimensions": [64, 4096], "max_item_tokens": 8192, "supported_endpoints": ["/v1/embeddings"]},
                {"id": UNLABELLED_ID},
            ]),
        );

        assert_eq!(ids, [CHAT_ID, UNLABELLED_ID]);
    }

    #[test_case::test_case(Protocol::Openai, COMPLETIONS_ID ; "chat_completions")]
    #[test_case::test_case(Protocol::OpenaiResponses, RESPONSES_ID ; "responses")]
    #[test_case::test_case(Protocol::Anthropic, MESSAGES_ID ; "messages")]
    fn discovery_keeps_models_its_protocol_can_call(protocol: Protocol, expected: &str) {
        let ids = discovered_ids(
            protocol,
            json!([
                {"id": COMPLETIONS_ID, "supported_endpoints": ["/v1/chat/completions"]},
                {"id": RESPONSES_ID, "supported_endpoints": ["/v1/responses"]},
                {"id": MESSAGES_ID, "supported_endpoints": ["/v1/messages"]},
            ]),
        );

        assert_eq!(ids, [expected]);
    }

    fn openai_def(model_id: &str) -> ProviderDef {
        serde_json::from_str(&format!(
            r#"{{"protocol":"openai","models":[{{"id":"{model_id}"}}]}}"#
        ))
        .unwrap()
    }

    const FIRST_SLUG: &str = "custom-a";
    const SECOND_SLUG: &str = "custom-b";
    const LAST_SLUG: &str = "custom-z";
    const BUILTIN_SLUG: &str = "anthropic";
    const BEST_ID: &str = "a-best";
    const DECLARED_ID: &str = "a-declared";
    const LISTED_ID: &str = "b-listed";
    const LAST_DEFAULT: &str = "custom-z/z-default";

    fn fallback_config() -> ProvidersConfig {
        let mut config = ProvidersConfig::default();
        config.upsert(BUILTIN_SLUG.into(), openai_def("builtin-model"));
        config.upsert(
            FIRST_SLUG.into(),
            serde_json::from_str(&format!(
                r#"{{"protocol":"openai","models":[{{"id":"{DECLARED_ID}"}}],"purposes":{{"best":["{BEST_ID}"]}}}}"#
            ))
            .unwrap(),
        );
        config.upsert(
            SECOND_SLUG.into(),
            serde_json::from_str(r#"{"protocol":"openai","discover_models":true}"#).unwrap(),
        );
        let mut last = openai_def("z-declared");
        last.default_model = Some(LAST_DEFAULT.into());
        config.upsert(LAST_SLUG.into(), last);
        config
    }

    fn listed(slug: &str) -> Vec<String> {
        match slug {
            FIRST_SLUG => vec![DECLARED_ID.into(), BEST_ID.into()],
            SECOND_SLUG => vec![LISTED_ID.into()],
            _ => Vec::new(),
        }
    }

    #[test_case::test_case(&[FIRST_SLUG, SECOND_SLUG, LAST_SLUG], None, Some("custom-a/a-best") ; "best_purpose_first")]
    #[test_case::test_case(&[FIRST_SLUG, SECOND_SLUG, LAST_SLUG], Some("custom-a/a-best"), Some("custom-a/a-declared") ; "policy_skips_a_model")]
    #[test_case::test_case(&[SECOND_SLUG, LAST_SLUG], None, Some("custom-b/b-listed") ; "provider_without_a_provider_account_skipped")]
    #[test_case::test_case(&[LAST_SLUG], None, Some(LAST_DEFAULT) ; "provider_default_model_first")]
    #[test_case::test_case(&[LAST_SLUG], Some(LAST_DEFAULT), Some("custom-z/z-declared") ; "declared_after_the_provider_default")]
    #[test_case::test_case(&[BUILTIN_SLUG], None, None ; "builtin_never_a_fallback")]
    fn fallback_spec_takes_the_first_usable_custom_model(
        with_provider_account: &[&str],
        refused: Option<&str>,
        expected: Option<&str>,
    ) {
        let spec = fallback_spec(
            &fallback_config(),
            listed,
            |slug| with_provider_account.contains(&slug),
            |spec| Some(spec) != refused,
        );

        assert_eq!(spec.as_deref(), expected);
    }

    fn purpose_def() -> ProviderDef {
        serde_json::from_str(
            r#"{
                "purposes": {
                    "fast": ["small", "small-special", "tiny"],
                    "best": ["large", "medium"]
                }
            }"#,
        )
        .unwrap()
    }

    #[test_case::test_case("small-v2", true, true, Some(ModelMarker::Fast) ; "small_default")]
    #[test_case::test_case("tiny-v2", true, false, Some(ModelMarker::Small) ; "small_non_default")]
    #[test_case::test_case("large-v2", false, true, Some(ModelMarker::Best) ; "non_small_default")]
    #[test_case::test_case("medium-v2", false, false, None ; "non_small_non_default")]
    fn custom_facts_preserve_lane_and_default(
        model_id: &str,
        small: bool,
        default: bool,
        marker: Option<ModelMarker>,
    ) {
        let facts = facts_from_def(&purpose_def(), model_id).unwrap();

        assert_eq!(facts.small, small);
        assert_eq!(facts.default, default);
        assert_eq!(facts.marker(), marker);
    }

    #[test]
    fn custom_default_comes_from_the_first_matching_prefix() {
        let facts = facts_from_def(&purpose_def(), "small-special-v2").unwrap();

        assert_eq!(
            facts,
            ModelFacts {
                small: true,
                default: true,
            }
        );
    }

    /// The protocol says how to frame the request, never what the weights are:
    /// every OpenAI-compatible local server used to inherit `ModelFamily::Gpt`
    /// and with it the Codex editor, vision, and a tool-example encoding that
    /// the OpenAI translations drop on the floor.
    #[test_case::test_case("openai" ; "chat completions")]
    #[test_case::test_case("openai-responses" ; "responses")]
    fn an_openai_shaped_protocol_never_implies_gpt_weights(protocol: &str) {
        let def: ProviderDef = serde_json::from_str(&format!(
            r#"{{"protocol":"{protocol}","models":[{{"id":"qwen3.8-27b-distill"}}]}}"#
        ))
        .unwrap();

        let model = model_from_def(
            &def,
            ProviderKind::OpenAi,
            "local-openai-shaped-test",
            "qwen3.8-27b-distill",
        );

        assert_eq!(model.family, ModelFamily::Generic, "{protocol}");
        assert!(
            !model.prefers_apply_patch(),
            "{protocol}: got the Codex editor"
        );
        assert!(!model.supports_vision(), "{protocol}: claimed vision");
        assert!(
            !model.supports_tool_examples(),
            "{protocol}: examples would go to `input_examples`, which the \
             OpenAI translations drop instead of sending"
        );
    }

    /// Declaring a capability is still how you get it; only the guess is gone.
    #[test]
    fn declared_capabilities_still_win_over_the_generic_default() {
        let def: ProviderDef = serde_json::from_str(
            r#"{"protocol":"openai","models":[{"id":"m","supports_vision":true,"supports_tool_examples":true}]}"#,
        )
        .unwrap();

        let model = model_from_def(&def, ProviderKind::OpenAi, "declared-caps-test", "m");

        assert!(model.supports_vision());
        assert!(model.supports_tool_examples());
    }

    /// An endpoint may speak a protocol and still refuse a PDF, so only a
    /// declaration attaches one, and only where Caudra can encode it.
    #[test_case::test_case("anthropic", Some(true), true ; "anthropic_declared")]
    #[test_case::test_case("openai-responses", Some(true), true ; "responses_declared")]
    #[test_case::test_case("anthropic", None, false ; "anthropic_undeclared")]
    #[test_case::test_case("openai", Some(true), false ; "chat_completions_has_no_encoder")]
    #[test_case::test_case("google", Some(true), false ; "google_has_no_encoder")]
    fn a_custom_model_reads_pdfs_only_when_declared_where_they_encode(
        protocol: &str,
        declared: Option<bool>,
        expected: bool,
    ) {
        let declared =
            declared.map_or_else(String::new, |value| format!(r#","supports_pdf":{value}"#));
        let def: ProviderDef = serde_json::from_str(&format!(
            r#"{{"protocol":"{protocol}","models":[{{"id":"m"{declared}}}]}}"#
        ))
        .unwrap();

        let model = model_from_def(&def, ProviderKind::OpenAi, "declared-pdf-test", "m");

        assert_eq!(model.supports_pdf, expected);
    }

    // `opencode` is a builtin whose slug is absent from the `builtin_provider`
    // inventory; the old guard leaked it into the picker, where it then resolved
    // as the builtin and silently dropped the custom model. Listing must skip
    // every builtin slug so a providers.toml entry can never shadow one.
    #[test]
    fn declared_specs_skip_builtin_named_entries_but_keep_custom() {
        let mut config = ProvidersConfig::default();
        config.upsert("opencode".to_string(), openai_def("shadow-model"));
        config.upsert("my-custom".to_string(), openai_def("real-model"));

        let specs = declared_specs_from(&config);
        assert!(
            !specs.iter().any(|s| s.starts_with("opencode/")),
            "builtin slug must be skipped in custom listing: {specs:?}"
        );
        assert!(specs.contains(&"my-custom/real-model".to_string()));

        // Resolution owns the builtin slug regardless of the providers.toml entry.
        let model = Model::from_spec("opencode/shadow-model").unwrap();
        assert_eq!(model.provider.as_ref(), "opencode");
    }

    // The exact regression this fixes: discovery parsed context_window but
    // never stored it, so custom models always got the protocol fallback.
    #[test]
    fn discovered_metadata_flows_into_custom_model_from_def() {
        let slug = "custom-discovery-metadata-test";
        let model_id = "vllm-model";
        let expected_window: u32 = 131_072;
        let expected_output: u32 = 8_192;

        crate::model_registry::set_known_models(
            slug,
            vec![ModelInfo {
                context_window: Some(expected_window),
                max_output_tokens: Some(expected_output),
                ..ModelInfo::id_only(model_id.to_string())
            }],
        );

        let def = openai_def(model_id);
        let model = model_from_def(&def, ProviderKind::OpenAi, slug, model_id);
        assert_eq!(model.context_window, expected_window);
        assert_eq!(model.max_output_tokens, Some(expected_output));
    }

    /// A strict OpenAI-compatible server 400s on `thinking`, so the effort has
    /// to travel as `reasoning_effort` or not at all. `none` only goes out
    /// when the model declared it; a model with no reasoning options must get
    /// a body with neither key.
    #[test_case::test_case(
        r#"[{"type":"effort","values":["none","low","xhigh"]}]"#,
        ThinkingConfig::Off => Some("none".to_string()) ; "declared_none_is_how_off_is_spelled"
    )]
    #[test_case::test_case(
        r#"[{"type":"effort","values":["none","low","xhigh"]}]"#,
        ThinkingConfig::Effort("xhigh".into()) => Some("xhigh".to_string()) ; "declared_level"
    )]
    #[test_case::test_case("[]", ThinkingConfig::Off => None ; "no_reasoning_options_sends_nothing")]
    #[test_case::test_case(
        "[]",
        ThinkingConfig::Effort("max".into()) => None ; "undeclared_effort_is_not_guessed"
    )]
    fn custom_openai_body_carries_effort_never_anthropic_thinking(
        reasoning_options: &str,
        thinking: ThinkingConfig,
    ) -> Option<String> {
        let def: ProviderDef = serde_json::from_str(&format!(
            r#"{{"protocol":"openai","models":[{{"id":"m","reasoning_options":{reasoning_options}}}]}}"#
        ))
        .unwrap();
        let model = model_from_def(&def, ProviderKind::OpenAi, "effort-body-test", "m");

        let body = dry_run(Protocol::Openai, &model, &[], "", thinking, None).body;

        assert!(body.get("thinking").is_none(), "{ANTHROPIC_KEY_LEAKED}");
        body.get("reasoning_effort")
            .map(|level| level.as_str().unwrap().to_string())
    }

    /// What an OpenAI-shaped endpoint is never sent, the model must not offer
    /// or report: without a declared ladder it takes no thinking setting, so a
    /// request carries no level and a task reports none.
    #[test_case::test_case("openai", "", false ; "chat_without_levels")]
    #[test_case::test_case("openai-responses", "", false ; "responses_without_levels")]
    #[test_case::test_case("openai", r#","reasoning_options":[{"type":"effort","values":["low","high"]}]"#, true ; "declared_levels")]
    #[test_case::test_case("openai", r#","supports_thinking":true"#, true ; "explicit_support_is_kept")]
    #[test_case::test_case("anthropic", "", true ; "anthropic_shape_keeps_its_default")]
    fn an_openai_shaped_model_takes_thinking_only_with_declared_levels(
        protocol: &str,
        declared: &str,
        expected: bool,
    ) {
        let def: ProviderDef = serde_json::from_str(&format!(
            r#"{{"protocol":"{protocol}","models":[{{"id":"m"{declared}}}]}}"#
        ))
        .unwrap();
        let kind = protocol_kind(def.protocol.unwrap());
        let model = model_from_def(&def, kind, "thinking-support-test", "m");
        let requested = RequestOptions {
            thinking: ThinkingConfig::Effort("max".into()),
            fast: false,
            ..RequestOptions::default()
        };

        assert_eq!(model.supports_thinking(), expected, "{protocol}");
        assert_eq!(requested.clamped(&model).thinking.is_enabled(), expected);
    }

    #[test]
    fn custom_chat_body_keeps_chat_completions_shape() {
        let model = model_from_def(
            &openai_def("m"),
            ProviderKind::OpenAi,
            "chat-body-test",
            "m",
        );

        let body = dry_run(
            Protocol::Openai,
            &model,
            &[Message::user("hello".into())],
            "system",
            ThinkingConfig::Off,
            None,
        )
        .body;

        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"], "hello");
        assert!(body.get("input").is_none());
        assert!(body.get("store").is_none());
    }

    #[test]
    fn custom_responses_body_carries_declared_options_and_full_history() {
        let def: ProviderDef = serde_json::from_str(
            r#"{"protocol":"openai-responses","models":[{"id":"m","max_output_tokens":8192,"reasoning_options":[{"type":"effort","values":["none","xhigh"]}]}]}"#,
        )
        .unwrap();
        let model = model_from_def(&def, ProviderKind::OpenAi, "responses-body-test", "m");

        let body = dry_run(
            Protocol::OpenaiResponses,
            &model,
            &[Message::user("hello".into())],
            "system",
            ThinkingConfig::Effort("xhigh".into()),
            None,
        )
        .body;

        assert_eq!(body["store"], false);
        assert_eq!(body["max_output_tokens"], 8192);
        assert_eq!(body["reasoning"]["effort"], "xhigh");
        assert_eq!(body["input"][0]["type"], "message");
        assert_eq!(body["input"][0]["content"][0]["text"], "hello");
        assert!(body.get("previous_response_id").is_none());
    }

    /// A custom endpoint is OpenAI-compatible by declaration, so both wire
    /// shapes carry the conversation key an OpenAI server routes caches by.
    #[test_case::test_case(Protocol::OpenaiResponses ; "responses")]
    #[test_case::test_case(Protocol::Openai ; "chat_completions")]
    fn custom_bodies_carry_the_conversation_cache_key(protocol: Protocol) {
        let model = model_from_def(
            &openai_def("m"),
            ProviderKind::OpenAi,
            "cache-key-test",
            "m",
        );
        let key = CacheKey::task(None, CACHE_KEY);

        let [keyed, unkeyed] = [Some(&key), None].map(|cache_key| {
            dry_run(protocol, &model, &[], "", ThinkingConfig::Off, cache_key).body
        });

        assert_eq!(keyed[responses::PROMPT_CACHE_KEY_FIELD], CACHE_KEY);
        assert!(unkeyed.get(responses::PROMPT_CACHE_KEY_FIELD).is_none());
    }

    #[test_case::test_case(Protocol::OpenaiResponses, RESPONSES_PATH ; "responses")]
    #[test_case::test_case(Protocol::Openai, CHAT_COMPLETIONS_PATH ; "chat_completions")]
    fn wire_request_posts_where_the_send_does(protocol: Protocol, path: &str) {
        let model = model_from_def(&openai_def("m"), ProviderKind::OpenAi, "wire-url-test", "m");

        let wire = dry_run(protocol, &model, &[], "", ThinkingConfig::Off, None);

        assert_eq!(wire.url, format!("{TEST_BASE_URL}{path}"));
        assert!(!wire.url.contains(TEST_API_KEY), "{CREDENTIAL_IN_URL}");
    }

    /// The breakpoint is a Responses content-block field the protocol says
    /// nothing about, so only an endpoint that declares it gets the developer
    /// message; every other body keeps `instructions`.
    #[test_case::test_case(r#"{"protocol":"openai-responses","models":[{"id":"m","supports_cache_breakpoints":true}]}"#, true ; "declared_on_the_model")]
    #[test_case::test_case(r#"{"protocol":"openai-responses","model_defaults":{"supports_cache_breakpoints":true},"models":[{"id":"m"}]}"#, true ; "declared_in_model_defaults")]
    #[test_case::test_case(r#"{"protocol":"openai-responses","models":[{"id":"m","supports_cache_breakpoints":false}]}"#, false ; "declared_off")]
    #[test_case::test_case(r#"{"protocol":"openai-responses","models":[{"id":"m"}]}"#, false ; "undeclared_stays_off")]
    fn custom_responses_body_marks_the_system_prompt_only_when_declared(def: &str, marked: bool) {
        let def: ProviderDef = serde_json::from_str(def).unwrap();
        let model = model_from_def(&def, ProviderKind::OpenAi, "cache-breakpoint-test", "m");

        let body = dry_run(
            Protocol::OpenaiResponses,
            &model,
            &[],
            SYSTEM_PROMPT,
            ThinkingConfig::Off,
            None,
        )
        .body;

        assert_eq!(model.supports_cache_breakpoints(), marked);
        assert_eq!(body.get(responses::INSTRUCTIONS_FIELD).is_none(), marked);
        let developer = &body["input"][0];
        assert_eq!(developer["role"] == responses::DEVELOPER_ROLE, marked);
        assert_eq!(
            developer["content"][0][responses::CACHE_BREAKPOINT_FIELD].is_object(),
            marked
        );
    }

    #[test_case::test_case(Protocol::Openai, &[CONTROL_SCHEMA, CONTROL_TEMPERATURE, CONTROL_SEED] ; "chat_completions")]
    #[test_case::test_case(Protocol::OpenaiResponses, &[CONTROL_SCHEMA, CONTROL_TEMPERATURE] ; "responses_has_no_seed")]
    fn controls_are_sent_or_refused(protocol: Protocol, sent: &[&str]) {
        let provider = CustomOpenAiProvider {
            compat: OpenAiCompatProvider::new(&CUSTOM_OPENAI_CONFIG, Timeouts::default()),
            auth: Arc::new(Mutex::new(ResolvedAuth {
                base_url: Some(TEST_BASE_URL.into()),
                ..ResolvedAuth::bearer(TEST_API_KEY)
            })),
            protocol,
        };
        let model = model_from_def(
            &ProviderDef::default(),
            ProviderKind::OpenAi,
            "local",
            CHAT_ID,
        );

        assert_eq!(sent_controls(&provider, &model), sent);
    }
}
