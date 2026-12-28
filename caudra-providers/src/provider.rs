use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use flume::Sender;
use jiff::Timestamp;
use serde_json::Value;
use strum::{Display, EnumIter, EnumString};
use tracing::{debug, warn};

use caudra_config::ModelPolicy;
use caudra_config::api_key::{ApiKeyError, ApiKeySetting};
use caudra_config::providers::{
    ProvidersConfig, builtin_provider, custom_api_key_env, global_providers_path,
};
use caudra_config::spaces::SpaceContext;
use caudra_storage::StateDir;
use caudra_storage::endpoint_usage::{UNGROUPED, endpoint_label};
use caudra_storage::thinking::{self, StoredThinking};

use crate::manifest::{ManifestRegistry, ProviderManifest};
use crate::model::{Model, ModelFamily, ModelInfo, ModelPurpose, TokenUsage};
use crate::model_data::Current;
use crate::provider_accounts::{
    Failover, RefusedProviderAccount, ResolvedProviderAccount, RoutedProvider,
    RoutedProviderAccount, lend_only_here, require_provider_account,
};
use crate::providers::Timeouts;
use crate::providers::anthropic::Anthropic;
use crate::providers::anthropic::bedrock;
use crate::providers::aperture::{self, Aperture};
use crate::providers::catalog::{self, OPENCODE_FAMILY_SLUGS, available, catalog_providers};
use crate::providers::copilot::auth::CopilotIdentity;
use crate::providers::copilot::{self, Copilot};
use crate::providers::custom;
use crate::providers::deepseek::DeepSeek;
use crate::providers::dynamic;
use crate::providers::google::Google;
use crate::providers::local::{LLAMACPP, LocalEndpoint, OLLAMA};
use crate::providers::mistral::{self, Mistral};
use crate::providers::openai::{OpenAi, SETUP_MODEL_SPEC};
use crate::providers::opencode::Opencode;
use crate::providers::openrouter::OpenRouter;
use crate::providers::synthetic::Synthetic;
use crate::providers::tensorx::TensorX;
use crate::providers::xai::{self, Xai};
use crate::providers::zai::{self, Zai};
use crate::timing::timed;
use crate::{
    AgentError, CacheKey, Message, ProviderEvent, ProviderUsage, ReasoningTransport,
    RequestOptions, StreamResponse,
};

const STATIC_FALLBACK_NOTE: &str = "using static fallback";
const UNREADABLE_API_KEY_WARNING: &str =
    "the provider's api_key cannot be read, so it sends neither that key nor its fallback variable";
const NO_FALLBACK_NOTE: &str = "no models listed";
const NO_WIRE_BODY: &str = "this provider does not describe its wire body";
pub(crate) const CONTROL_SCHEMA: &str = "a JSON schema";
pub(crate) const CONTROL_TEMPERATURE: &str = "a temperature";
pub(crate) const CONTROL_SEED: &str = "a seed";
const NOT_SENT: &str = "Caudra cannot send one to this provider";
const POST: &str = "POST";
const SETUP_THINKING_EFFORT: &str = "medium";
/// What usage views call the row of endpoints that count under no provider.
pub const UNGROUPED_NAME: &str = "Model endpoints";
/// Anthropic's default `ephemeral` breakpoint lifetime, the only one Caudra sets.
const EPHEMERAL_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
/// The providers Caudra takes a model from, in order, when the user named none.
pub const PROVIDER_PRIORITY: &[&str] = &[
    "anthropic",
    "openai",
    "xai",
    "copilot",
    "copilot-enterprise",
    "zai",
    "synthetic",
    "deepseek",
];

/// Where the provider accounts of a provider may come from besides `caudra auth login`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CredentialSpec {
    /// The environment variables an implicit provider account may come from, the
    /// first set one winning: the one a whole `api_key = "{env:NAME}"` names,
    /// then the provider's fallback.
    pub env_vars: Vec<String>,
    /// The provider runs with no credential at all.
    pub keyless: bool,
    /// `caudra auth login` signs in instead of only storing a key.
    pub oauth: bool,
    /// The provider-level `api_key` in `providers.toml`, unless it is a
    /// whole `{env:NAME}`, which [`Self::env_vars`] reads instead.
    pub config_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, EnumIter)]
#[strum(serialize_all = "kebab-case")]
pub enum ProviderKind {
    Anthropic,
    #[strum(serialize = "openai")]
    OpenAi,
    Google,
    Copilot,
    CopilotEnterprise,
    Ollama,
    LlamaCpp,
    Mistral,
    Zai,
    #[strum(serialize = "deepseek")]
    DeepSeek,
    #[strum(serialize = "openrouter")]
    OpenRouter,
    Synthetic,
    #[strum(serialize = "tensorx")]
    TensorX,
    #[strum(serialize = "opencode")]
    Opencode,
    #[strum(serialize = "xai")]
    Xai,
    Aperture,
}

impl ProviderKind {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic",
            Self::OpenAi => "OpenAI",
            Self::Google => "Google",
            Self::Copilot => CopilotIdentity::Public.display_name(),
            Self::CopilotEnterprise => CopilotIdentity::Enterprise.display_name(),
            Self::Ollama => "Ollama",
            Self::LlamaCpp => "LlamaCpp",
            Self::Mistral => "Mistral",
            Self::Zai => "Z.AI",
            Self::DeepSeek => "DeepSeek",
            Self::OpenRouter => "OpenRouter",
            Self::Synthetic => "Synthetic",
            Self::TensorX => "TensorX",
            Self::Opencode => "Opencode Zen",
            Self::Xai => "xAI",
            Self::Aperture => "Aperture",
        }
    }

    pub const fn api_key_env(self) -> &'static str {
        match self {
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::OpenAi => "OPENAI_API_KEY",
            Self::Google => "GEMINI_API_KEY",
            Self::Copilot => copilot::PUBLIC_TOKEN_ENV,
            Self::CopilotEnterprise => copilot::ENTERPRISE_TOKEN_ENV,
            Self::Ollama => "OLLAMA_API_KEY",
            Self::LlamaCpp => "LLAMA_CPP_API_KEY",
            Self::Mistral => "MISTRAL_API_KEY",
            Self::Zai => "ZHIPU_API_KEY",
            Self::DeepSeek => "DEEPSEEK_API_KEY",
            Self::OpenRouter => "OPENROUTER_API_KEY",
            Self::Synthetic => "SYNTHETIC_API_KEY",
            Self::TensorX => "TENSORX_API_KEY",
            Self::Opencode => "OPENCODE_API_KEY",
            Self::Xai => "XAI_API_KEY",
            Self::Aperture => "",
        }
    }

    pub const fn base_url(self) -> &'static str {
        match self {
            Self::Anthropic => "https://api.anthropic.com/v1/messages",
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Google => "https://generativelanguage.googleapis.com/v1beta",
            Self::Copilot => {
                "https://api.githubcopilot.com (or GraphQL-discovered Copilot API endpoint)"
            }
            Self::CopilotEnterprise => "https://copilot-api.<enterprise-host>",
            Self::Ollama => "http://localhost:11434/v1",
            Self::LlamaCpp => "http://localhost:8080/v1",
            Self::Mistral => "https://api.mistral.ai/v1",
            Self::Zai => "https://api.z.ai/api/paas/v4",
            Self::DeepSeek => "https://api.deepseek.com",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::Synthetic => "https://api.synthetic.new/openai/v1",
            Self::TensorX => "https://api.tensorx.ai/v1",
            Self::Opencode => "https://opencode.ai/zen/v1",
            Self::Xai => "https://api.x.ai/v1",
            Self::Aperture => "Aperture gateway (set APERTURE_HOST)",
        }
    }

    pub const fn features(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => {
                Some("Prompt caching, thinking mode (adaptive/budgeted), advanced tool use")
            }
            Self::Google => Some("Native Gemini API with thinking support"),
            Self::Copilot => Some("Native Copilot Chat HTTP API with model endpoint discovery"),
            Self::CopilotEnterprise => {
                Some("Native Copilot Chat HTTP API for one GitHub Enterprise host")
            }
            Self::Ollama => {
                Some("Local or remote inference via OLLAMA_HOST, cloud fallback via OLLAMA_API_KEY")
            }
            Self::LlamaCpp => Some(
                "Local or remote inference via LLAMA_CPP_HOST, set optional key via LLAMA_CPP_API_KEY",
            ),
            Self::Synthetic => {
                Some("Reasoning effort support (low/medium/high), open-weight models")
            }
            Self::TensorX => Some("Open-weight models, zero data retention, prompt caching"),
            Self::DeepSeek => Some("Thinking mode toggle (on/off), open-weight models"),
            Self::OpenRouter => {
                Some("300+ models from all providers, prompt caching, provider routing")
            }
            Self::Opencode => Some("Models from the bundled catalog, including Opencode Zen"),
            Self::Xai => Some(
                "OAuth login, account-specific model catalog, Grok reasoning (low/medium/high/xhigh)",
            ),
            Self::Aperture => Some(
                "Tailscale Aperture LLM gateway; set APERTURE_HOST or configure in providers.toml",
            ),
            _ => None,
        }
    }

    pub const fn family(self) -> ModelFamily {
        match self {
            Self::Anthropic => ModelFamily::Claude,
            Self::OpenAi => ModelFamily::Gpt,
            Self::Google => ModelFamily::Gemini,
            Self::Copilot | Self::CopilotEnterprise => ModelFamily::Generic,
            Self::Ollama => ModelFamily::Generic,
            Self::LlamaCpp => ModelFamily::Generic,
            Self::Mistral => ModelFamily::Generic,
            Self::Zai => ModelFamily::Glm,
            Self::DeepSeek => ModelFamily::Generic,
            Self::OpenRouter => ModelFamily::Generic,
            Self::Synthetic => ModelFamily::Synthetic,
            Self::TensorX => ModelFamily::Generic,
            Self::Opencode => ModelFamily::Generic,
            Self::Xai => ModelFamily::Generic,
            Self::Aperture => ModelFamily::Generic,
        }
    }

    /// `None` when we honestly don't know the output window: llama.cpp
    /// serves whatever model the user loaded, and TensorX rejects explicit
    /// max_tokens (see tensorx.rs). Unknown means "don't limit", never
    /// "assume small"; a `0` sentinel here once silently capped llama.cpp
    /// thinking budgets at the floor.
    pub const fn fallback_max_output(self) -> Option<u32> {
        match self {
            Self::Anthropic => Some(128_000),
            Self::OpenAi => Some(100_000),
            Self::Google => Some(65_536),
            Self::Copilot | Self::CopilotEnterprise => Some(100_000),
            Self::Ollama => Some(16_384),
            Self::LlamaCpp => None,
            Self::Mistral => None,
            Self::Zai => Some(16_000),
            Self::DeepSeek => Some(384_000),
            Self::OpenRouter => Some(128_000),
            Self::Synthetic => Some(32_000),
            Self::TensorX => None,
            Self::Opencode => Some(128_000),
            Self::Xai => Some(131_072),
            Self::Aperture => Some(16_384),
        }
    }

    pub const fn fallback_context_window(self) -> u32 {
        match self {
            Self::Anthropic => 200_000,
            Self::OpenAi => 200_000,
            Self::Google => 1_000_000,
            Self::Copilot | Self::CopilotEnterprise => 200_000,
            Self::Ollama => 128_000,
            Self::LlamaCpp => 128_000,
            Self::Mistral => 128_000,
            Self::Zai => 128_000,
            Self::DeepSeek => 1_000_000,
            Self::OpenRouter => 200_000,
            Self::Synthetic => 128_000,
            Self::TensorX => 200_000,
            Self::Opencode => 256_000,
            Self::Xai => 500_000,
            Self::Aperture => 128_000,
        }
    }

    /// Bedrock and the cloud SDKs bring their own credentials, so a provider
    /// built on them ignores `provider_account`.
    pub fn create(
        self,
        provider_account: &ResolvedProviderAccount,
        timeouts: Timeouts,
    ) -> Result<Box<dyn Provider>, AgentError> {
        match self {
            Self::Anthropic => {
                if bedrock::is_enabled() {
                    Ok(Box::new(bedrock::Bedrock::new(timeouts)?))
                } else {
                    Ok(Box::new(Anthropic::new(provider_account, timeouts)?))
                }
            }
            Self::OpenAi => Ok(Box::new(OpenAi::new(provider_account, timeouts)?)),
            Self::Google => Ok(Box::new(Google::new(provider_account, timeouts)?)),
            Self::Copilot => Ok(Box::new(Copilot::new(
                provider_account,
                CopilotIdentity::Public,
                timeouts,
            )?)),
            Self::CopilotEnterprise => Ok(Box::new(Copilot::new(
                provider_account,
                CopilotIdentity::Enterprise,
                timeouts,
            )?)),
            Self::Ollama => Ok(Box::new(LocalEndpoint::new(
                &OLLAMA,
                provider_account,
                timeouts,
            )?)),
            Self::LlamaCpp => Ok(Box::new(LocalEndpoint::new(
                &LLAMACPP,
                provider_account,
                timeouts,
            )?)),
            Self::Mistral => Ok(Box::new(Mistral::new(provider_account, timeouts)?)),
            Self::Zai => Ok(Box::new(Zai::new(provider_account, timeouts)?)),
            Self::DeepSeek => Ok(Box::new(DeepSeek::new(provider_account, timeouts)?)),
            Self::OpenRouter => Ok(Box::new(OpenRouter::new(provider_account, timeouts)?)),
            Self::Synthetic => Ok(Box::new(Synthetic::new(provider_account, timeouts)?)),
            Self::TensorX => Ok(Box::new(TensorX::new(provider_account, timeouts)?)),
            Self::Opencode => Ok(Box::new(Opencode::new(provider_account, timeouts)?)),
            Self::Xai => Ok(Box::new(Xai::new(provider_account, timeouts)?)),
            Self::Aperture => Ok(Box::new(Aperture::new(provider_account, timeouts)?)),
        }
    }

    fn credential_env_vars(self, slug: &str) -> Vec<String> {
        let names: &[&str] = match self {
            Self::Copilot => CopilotIdentity::Public.token_env_vars(),
            Self::CopilotEnterprise => CopilotIdentity::Enterprise.token_env_vars(),
            Self::Opencode => return catalog::credential_env_vars(slug).unwrap_or_default(),
            _ => &[builtin_provider(slug).map_or("", |builtin| builtin.default_api_key_env)],
        };
        names
            .iter()
            .filter(|name| !name.is_empty())
            .map(|name| (*name).to_owned())
            .collect()
    }

    /// Local servers and gateways need no key, Bedrock signs with AWS
    /// credentials, and Opencode Zen serves its free models without one.
    fn keyless(self) -> bool {
        match self {
            Self::Ollama | Self::LlamaCpp | Self::Aperture | Self::Opencode => true,
            Self::Anthropic => bedrock::is_enabled(),
            _ => false,
        }
    }

    const fn signs_in(self) -> bool {
        matches!(
            self,
            Self::Anthropic | Self::OpenAi | Self::Xai | Self::Copilot | Self::CopilotEnterprise
        )
    }
}

/// How the provider accounts of `slug` may be supplied. Fails for a slug no provider
/// answers to, with the message building one would give.
pub fn credential_spec(slug: &str) -> Result<CredentialSpec, AgentError> {
    credential_spec_in(slug, &crate::model_data::current())
}

pub(crate) fn credential_spec_in(slug: &str, data: &Current) -> Result<CredentialSpec, AgentError> {
    let config = ProvidersConfig::load();
    let definition = config.get(slug);
    let api_key = definition.and_then(|definition| definition.api_key.as_ref());
    let disabled = api_key.is_some_and(ApiKeySetting::is_disabled);
    let (written_key, unreadable) = match api_key.map(config_key).transpose() {
        Ok(key) => (key.flatten(), false),
        Err(error) => {
            warn!(provider = slug, %error, "{UNREADABLE_API_KEY_WARNING}");
            (None, true)
        }
    };
    let spec = |fallback: Vec<String>, keyless: bool, oauth: bool| CredentialSpec {
        env_vars: key_env_vars(api_key, fallback, unreadable),
        keyless: (keyless && !unreadable) || disabled,
        oauth,
        config_key: written_key.clone(),
    };
    if let Ok(kind) = ProviderKind::from_str(slug) {
        let fallback = if kind == ProviderKind::Opencode {
            data.catalog
                .provider(slug)
                .map(|provider| provider.env_keys)
                .unwrap_or_default()
        } else {
            kind.credential_env_vars(slug)
        };
        return Ok(spec(fallback, kind.keyless(), kind.signs_in()));
    }
    if dynamic::display_name(slug).is_some() {
        return Ok(spec(Vec::new(), true, false));
    }
    if config.is_hub_defined(slug) {
        return Ok(CredentialSpec::default());
    }
    if definition.is_some() && custom::base_kind(slug).is_some() {
        return Ok(spec(custom_fallback(slug, api_key), false, false));
    }
    match data
        .catalog
        .provider(slug)
        .map(|provider| provider.env_keys)
    {
        Some(env_vars) => Ok(spec(env_vars, OPENCODE_FAMILY_SLUGS.contains(&slug), false)),
        None => Err(AgentError::Config {
            message: catalog::unresolved_slug_reason(slug),
        }),
    }
}

/// The variable a whole `api_key = "{env:NAME}"` names, then `fallback`.
/// `api_key = ""` reads none, and an `api_key` that cannot be read reads
/// no fallback in its place.
fn key_env_vars(
    api_key: Option<&ApiKeySetting>,
    fallback: Vec<String>,
    unreadable: bool,
) -> Vec<String> {
    match api_key {
        Some(ApiKeySetting::Disabled) => Vec::new(),
        Some(api_key) => api_key
            .env_name()
            .map(str::to_owned)
            .into_iter()
            .chain(fallback.into_iter().filter(|_| !unreadable))
            .collect(),
        None => fallback,
    }
}

/// `<SLUG>_API_KEY`, which a custom provider reads only when it writes no
/// `api_key`, as before version 6 it read no variable beside one.
fn custom_fallback(slug: &str, api_key: Option<&ApiKeySetting>) -> Vec<String> {
    match api_key {
        Some(_) => Vec::new(),
        None => vec![custom_api_key_env(slug)],
    }
}

/// The key a provider-level `api_key` other than a whole `{env:NAME}`
/// holds, its references read now. One that cannot be read fails, so the
/// provider sends no fallback in its place, and [`unreadable_api_key`]
/// names it when no other account signs in.
fn config_key(api_key: &ApiKeySetting) -> Result<Option<String>, ApiKeyError> {
    if api_key.env_name().is_some() {
        return Ok(None);
    }
    api_key.resolve(&global_providers_path())
}

/// Why an `api_key` of `slug`, its own or an account's, cannot be read.
pub(crate) fn unreadable_api_key(slug: &str) -> Option<ApiKeyError> {
    let config = ProvidersConfig::load();
    let definition = config.get(slug)?;
    let path = global_providers_path();
    definition
        .api_key
        .iter()
        .chain(
            definition
                .accounts
                .iter()
                .filter_map(|account| account.api_key.as_ref()),
        )
        .find_map(|api_key| api_key.resolve(&path).err())
}

/// The provider for `slug` signing in as `provider_account`.
pub(crate) fn create_for_provider_account(
    slug: &str,
    provider_account: &ResolvedProviderAccount,
    timeouts: Timeouts,
    data: &Arc<Current>,
) -> Result<Box<dyn Provider>, AgentError> {
    if slug == "opencode" {
        return Ok(Box::new(Opencode::with_catalog(
            provider_account,
            timeouts,
            Arc::clone(data),
        )?));
    }
    if let Ok(kind) = ProviderKind::from_str(slug) {
        return kind.create(provider_account, timeouts);
    }
    if dynamic::display_name(slug).is_some() {
        return dynamic::create(slug, timeouts, data);
    }
    if custom::base_kind(slug).is_some() {
        return custom::create(slug, provider_account, timeouts);
    }
    if let Some(provider) = catalog::try_create(&data.catalog, slug, provider_account, timeouts) {
        return provider;
    }
    Err(AgentError::Config {
        message: catalog::unresolved_slug_reason(slug),
    })
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The request a provider sends for one turn, minus its headers. Credentials
/// only ever travel in headers, so a `WireRequest` is safe to show as-is.
#[derive(Debug, Clone, PartialEq)]
pub struct WireRequest {
    pub method: &'static str,
    pub url: String,
    pub body: Value,
}

impl WireRequest {
    pub fn post(url: String, body: Value) -> Self {
        Self {
            method: POST,
            url,
            body,
        }
    }
}

/// A turn's request kept ready to send again with no output, so the prompt
/// cache it wrote outlives a wait for the next turn. Only a provider that bills
/// such a send as a plain cache read hands one out.
pub trait CacheWarm: Send + Sync {
    /// How long the entry lives after a send refreshes it.
    fn ttl(&self) -> Duration;

    /// The provider account every warm goes to, when a router chose it.
    fn provider_account(&self) -> Option<&RoutedProviderAccount> {
        None
    }

    /// Sends the request once, never retrying and never refreshing
    /// credentials, and returns what it was billed.
    fn warm(&self) -> BoxFuture<'_, Result<TokenUsage, AgentError>>;
}

/// The words of a [`Provider::refuses`] answer: the model, the control, and why.
pub(crate) fn refusal(model: &Model, control: &str, reason: &str) -> String {
    format!("{} does not take {control}: {reason}", model.spec())
}

pub trait Provider: Send + Sync {
    fn same_model_route(&self, _model: &Model, _data: &Current) -> bool {
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        opts: RequestOptions,
        cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>>;

    /// What [`Self::stream_message`] would send for the same inputs, built by
    /// the code the send runs. A dry run: it reads only in-memory auth
    /// snapshots, warm caches, and local config and credential files. It never
    /// refreshes credentials or touches the network, so whatever only a send
    /// could resolve is reported as an error instead.
    fn wire_request(
        &self,
        _model: &Model,
        _messages: &[Message],
        _system: &str,
        _tools: &Value,
        _opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        Err(AgentError::Config {
            message: NO_WIRE_BODY.into(),
        })
    }

    /// Why this provider cannot honor the [`crate::OutputControls`] in `opts`,
    /// asked before every send so none is dropped on the way to the wire. A
    /// provider that puts them there says so by overriding this.
    fn refuses(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        let control = if opts.schema().is_some() {
            CONTROL_SCHEMA
        } else if opts.temperature().is_some() {
            CONTROL_TEMPERATURE
        } else if opts.seed().is_some() {
            CONTROL_SEED
        } else {
            return None;
        };
        Some(refusal(model, control, NOT_SENT))
    }

    /// Why a call with no conversation yet cannot use the requested controls.
    fn refuses_new_call(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        self.refuses(model, opts)
    }

    /// The request [`Self::stream_message`] just sent for the same inputs,
    /// ready to re-send with no output. `None` when the provider cannot warm
    /// its cache that way, or not for this request.
    fn cache_warmer(
        &self,
        _model: &Model,
        _messages: &[Message],
        _system: &str,
        _tools: &Value,
        _opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Option<Box<dyn CacheWarm>> {
        None
    }

    /// How long [`Self::cache_warmer`]'s warm would keep the entry for a
    /// request with these options, decided without building the request, so
    /// warming that is off can still say what it would have done.
    fn cache_warm_ttl(
        &self,
        _model: &Model,
        _opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Option<Duration> {
        None
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>>;

    /// Fetch provider-side usage quota (remaining percentage / reset times).
    /// `Ok(None)` means the provider does not expose a programmatic usage endpoint.
    fn fetch_usage(&self) -> BoxFuture<'_, Result<Option<ProviderUsage>, AgentError>> {
        Box::pin(async { Ok(None) })
    }

    /// The usage limits alone, with nothing [`Self::fetch_usage`] asks
    /// beside them, such as the provider account's profile.
    fn fetch_quota(&self) -> BoxFuture<'_, Result<Option<ProviderUsage>, AgentError>> {
        self.fetch_usage()
    }

    fn refresh_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    /// Renews an OAuth token that is near expiry, never forcing a refresh of
    /// one that is still good.
    fn renew_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn reload_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn reload_auth_if_changed(&self) -> BoxFuture<'_, Result<bool, AgentError>> {
        Box::pin(async { Ok(false) })
    }

    /// Called with the error of a request made in `space`, before the agent
    /// waits to retry it. A provider with several provider accounts may move the
    /// conversation `cache_key` names to another one, so the retry should go out
    /// at once.
    fn failover<'a>(
        &'a self,
        _error: &'a AgentError,
        _space: Option<&'a SpaceContext>,
        _cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Failover> {
        Box::pin(async { Failover::STAY })
    }

    /// The provider account the conversation `cache_key` last went out under,
    /// for a refusal of its sign-in to name.
    fn refused_provider_account(
        &self,
        _cache_key: Option<&CacheKey>,
    ) -> Option<RefusedProviderAccount> {
        None
    }

    /// An adjustment that replaces the window or the output cap ends with
    /// `Model::apply_declared_limits`, so what `providers.toml` declares
    /// still wins. One that only narrows the window, like the OpenAI Coding
    /// Plan cap, may leave it as is.
    fn adjust_model(&self, _model: &mut Model) {}

    fn reasoning_transport(&self, _model: &Model) -> ReasoningTransport {
        ReasoningTransport::Other
    }

    /// How long a cached prompt prefix outlives its last use, where the wire
    /// protocol states it. `None` when it is unknown, which never counts as
    /// expired.
    fn prompt_cache_ttl(&self, model: &Model) -> Option<Duration> {
        (self.reasoning_transport(model) == ReasoningTransport::AnthropicMessages)
            .then_some(EPHEMERAL_CACHE_TTL)
    }
}

pub fn seed_setup_thinking(storage: &StateDir, model_spec: &str) {
    if let Some(seed) = setup_thinking(model_spec)
        && thinking::read(storage, model_spec).is_none()
    {
        thinking::persist(storage, model_spec, &seed);
    }
}

/// The level [`seed_setup_thinking`] gives `model_spec` when nothing was chosen for it yet.
pub fn setup_thinking(model_spec: &str) -> Option<StoredThinking> {
    (model_spec == SETUP_MODEL_SPEC).then(|| StoredThinking::Effort {
        level: SETUP_THINKING_EFFORT.into(),
    })
}

pub fn provider_for_slug(slug: &str, timeouts: Timeouts) -> Result<Box<dyn Provider>, AgentError> {
    crate::cassette::intercept(|| build_provider(slug, timeouts))
}

fn build_provider(slug: &str, timeouts: Timeouts) -> Result<Box<dyn Provider>, AgentError> {
    Ok(timed(slug, Box::new(RoutedProvider::new(slug, timeouts)?)))
}

pub fn provider_available(slug: &str) -> bool {
    provider_for_slug(slug, Timeouts::default()).is_ok()
}

/// The name the user knows `slug` by: the `display_name` that `config`
/// gives it, which a hub-defined provider takes from the hub, else the
/// built-in, dynamic or catalog provider's own name, else the slug.
pub fn provider_display_name(slug: &str, config: &ProvidersConfig) -> String {
    if let Some(name) = config.get(slug).and_then(|def| def.display_name.as_ref()) {
        return name.clone();
    }
    known_display_name(slug).unwrap_or_else(|| slug.to_owned())
}

/// Whether `slug` names a provider `config` defines, or a built-in, dynamic
/// or catalog one.
pub fn provider_known(slug: &str, config: &ProvidersConfig) -> bool {
    config.get(slug).is_some() || known_display_name(slug).is_some()
}

fn known_display_name(slug: &str) -> Option<String> {
    if let Ok(kind) = ProviderKind::from_str(slug) {
        return Some(kind.display_name().to_owned());
    }
    dynamic::display_name(slug)
        .map(str::to_owned)
        .or_else(|| catalog::catalog_display_name(slug))
        .or_else(|| builtin_provider(slug).map(|builtin| builtin.display_name.to_owned()))
}

/// The name usage views show spend filed under `provider` by: a named
/// endpoint's by its name and class, the row of endpoints that count under
/// no provider as such, a provider's by [`provider_display_name`].
pub fn usage_provider_name(provider: &str, config: &ProvidersConfig) -> String {
    if provider == UNGROUPED {
        return UNGROUPED_NAME.to_owned();
    }
    endpoint_label(provider).unwrap_or_else(|| provider_display_name(provider, config))
}

/// How usage views name a `provider/model` row: an endpoint's model after
/// the endpoint, such as `ninfer (decision model) · decision-1`, any other
/// as it is.
pub fn usage_model_name(model: &str) -> String {
    model
        .split_once('/')
        .and_then(|(provider, model)| Some(format!("{} · {model}", endpoint_label(provider)?)))
        .unwrap_or_else(|| model.to_owned())
}

/// The curated default for `purpose` of each signed-in provider in [`PROVIDER_PRIORITY`] that
/// `policy` allows, in that order. Only a table's declared default qualifies, so a premium model
/// beside it, such as Fable, is never picked for a user who did not name it.
pub fn signed_in_defaults(
    purpose: ModelPurpose,
    policy: &ModelPolicy,
) -> impl Iterator<Item = Model> + '_ {
    PROVIDER_PRIORITY
        .iter()
        .filter(|slug| provider_available(slug))
        .filter_map(move |slug| Model::curated_default(slug, purpose))
        .filter(|model| policy.allows(&model.spec()))
}

/// The model a run opens on when nobody named one `policy` allows: the first
/// of [`signed_in_defaults`], else a custom provider's, else one that the
/// limits of the space name.
pub fn available_default(policy: &ModelPolicy) -> Option<Model> {
    [ModelPurpose::Best, ModelPurpose::Fast]
        .into_iter()
        .find_map(|purpose| signed_in_defaults(purpose, policy).next())
        .or_else(|| custom_default(policy))
        .or_else(|| {
            let named = policy.named_models().into_iter();
            named
                .filter_map(|spec| Model::from_spec(&spec).ok())
                .find(|model| provider_available(&model.provider))
        })
}

/// The first allowed model of the `providers.toml` custom providers with a
/// provider account, in the order `custom::fallback_spec` gives. Models a
/// server listed count only once this process ran discovery, since listings
/// are not kept on disk.
fn custom_default(policy: &ModelPolicy) -> Option<Model> {
    let spec = custom::fallback_spec(
        &ProvidersConfig::load(),
        crate::model_registry::known_ids,
        |slug| require_provider_account(slug).is_ok(),
        |spec| policy.allows(spec),
    )?;
    Model::from_spec(&spec).ok()
}

/// Non-blocking variant of [`provider_available`] for offline model discovery:
/// catalog-backed slugs use the snapshot and locally available credentials.
fn provider_available_offline(slug: &str) -> bool {
    if ProviderKind::from_str(slug).is_ok()
        || dynamic::display_name(slug).is_some()
        || crate::providers::custom::base_kind(slug).is_some()
    {
        return provider_available(slug);
    }
    available(slug) && !lend_only_here(slug)
}

pub fn from_model(model: &mut Model, timeouts: Timeouts) -> Result<Box<dyn Provider>, AgentError> {
    loop {
        let revision = crate::model_data::current().revision;
        if model.model_revision != revision {
            *model = Model::from_spec(&model.spec()).map_err(|error| AgentError::Config {
                message: error.to_string(),
            })?;
        }
        let provider = provider_for_slug(&model.provider, timeouts)?;
        if crate::model_data::current().revision != revision {
            continue;
        }
        provider.adjust_model(model);
        debug!(provider = %model.provider, model = %model.id, "provider created");
        return Ok(provider);
    }
}

/// Adjust a model against its provider's static table without retaining the
/// provider. Used to reconcile a resumed model so it matches one started
/// fresh (e.g. inherited thinking support for a routed Aperture model).
pub fn adjust_model(model: &mut Model, timeouts: Timeouts) -> Result<(), AgentError> {
    // Script-backed providers adjust nothing but run their auth script at
    // construction; resumed-session callers sit on the UI thread and must
    // not wait on that.
    if dynamic::display_name(&model.provider).is_some() {
        return Ok(());
    }
    provider_for_slug(&model.provider, timeouts)?.adjust_model(model);
    Ok(())
}

pub fn adjust_model_for_inspection(model: &mut Model) {
    if let Ok(kind) = ProviderKind::from_str(&model.provider) {
        adjust_model_metadata(kind, model);
    }
}

pub(crate) fn adjust_model_metadata(kind: ProviderKind, model: &mut Model) {
    match kind {
        ProviderKind::Aperture => aperture::adjust_model_for_inspection(model),
        ProviderKind::Mistral => mistral::adjust_model(model),
        ProviderKind::Zai => zai::adjust_model(model),
        ProviderKind::Xai => xai::catalog::adjust_model(model),
        _ => {}
    }
}

pub fn from_model_fallback(model: &mut Model, timeouts: Timeouts) -> Box<dyn Provider> {
    match from_model(model, timeouts) {
        Ok(provider) => provider,
        Err(e) => {
            warn!(error = %e, "provider creation failed, using unconfigured provider");
            unconfigured()
        }
    }
}

/// A provider whose every request asks for a login.
pub fn unconfigured() -> Box<dyn Provider> {
    Box::new(UnconfiguredProvider)
}

struct UnconfiguredProvider;

const NOT_CONFIGURED: &str = "no provider configured — run /login or `caudra auth login`";

fn not_configured() -> AgentError {
    AgentError::Config {
        message: NOT_CONFIGURED.to_string(),
    }
}

impl Provider for UnconfiguredProvider {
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
        Box::pin(async { Err(not_configured()) })
    }

    fn wire_request(
        &self,
        _model: &Model,
        _messages: &[Message],
        _system: &str,
        _tools: &Value,
        _opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        Err(not_configured())
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Err(not_configured()) })
    }
}

pub async fn from_model_async(
    model: &mut Model,
    timeouts: Timeouts,
) -> Result<Box<dyn Provider>, AgentError> {
    let slug = Arc::clone(&model.provider);
    let id = model.id.clone();
    let provider = smol::unblock(move || provider_for_slug(&slug, timeouts)).await?;
    provider.adjust_model(model);
    debug!(provider = %model.provider, model = %id, "provider created");
    Ok(provider)
}

pub struct ModelBatch {
    pub models: Vec<String>,
    pub warnings: Vec<String>,
}

fn register_listed_models(slug: &str, models: Vec<ModelInfo>) -> Vec<String> {
    let specs = models
        .iter()
        .map(|model| format!("{slug}/{}", model.id))
        .collect();
    crate::model_registry::set_known_models(slug, models);
    specs
}

/// `slug/prefix` for every prefix of the entries `manifest` lists at `at`, so
/// a model past its shutdown day drops out of every list built from a table.
fn static_specs(manifest: &ProviderManifest, at: Timestamp) -> Vec<String> {
    manifest
        .listed_models_at(at)
        .flat_map(|entry| entry.prefixes)
        .map(|prefix| format!("{}/{prefix}", manifest.slug))
        .collect()
}

/// The models the static table of built-in provider `slug` lists now.
pub(crate) fn built_in_specs(slug: &str) -> Vec<String> {
    ManifestRegistry::builtins()
        .iter()
        .filter(|manifest| manifest.slug == slug)
        .flat_map(|manifest| static_specs(manifest, Timestamp::now()))
        .collect()
}

/// Offline version of model discovery: returns specs from static tables
/// and configured dynamic providers. See [`fetch_all_models`] for live lookups.
/// Catalog-backed providers come from the current snapshot.
pub fn available_model_specs(policy: &ModelPolicy) -> Vec<String> {
    let mut specs: Vec<String> = ManifestRegistry::builtins()
        .iter()
        .filter(|m| provider_available_offline(m.slug))
        .flat_map(|m| static_specs(m, Timestamp::now()))
        .collect();
    for slug in dynamic::discovered_slugs() {
        specs.extend(dynamic::dynamic_model_specs_for(slug));
    }
    for spec in crate::providers::custom::declared_model_specs() {
        if !specs.contains(&spec) {
            specs.push(spec);
        }
    }
    for cat in catalog_providers() {
        if ProviderKind::from_str(&cat.slug).is_ok()
            || dynamic::base_for_slug(&cat.slug).is_some()
            || crate::providers::custom::base_kind(&cat.slug).is_some()
            || OPENCODE_FAMILY_SLUGS.contains(&cat.slug.as_str())
        {
            continue;
        }
        if !provider_available(&cat.slug) {
            continue;
        }
        for model_id in cat.models.keys() {
            let spec = format!("{}/{}", cat.slug, model_id);
            if !specs.contains(&spec) {
                specs.push(spec);
            }
        }
    }
    specs.retain(|spec| policy.allows(spec));
    specs
}

/// What a task may be delegated to: [`available_model_specs`] plus every model
/// a live listing registered this session, within `policy`.
pub fn delegable_model_specs(policy: &ModelPolicy) -> Vec<String> {
    let mut specs = available_model_specs(policy);
    let mut seen: HashSet<String> = specs.iter().cloned().collect();
    specs.extend(
        crate::model_registry::known_specs()
            .into_iter()
            .filter(|spec| policy.allows(spec) && seen.insert(spec.clone())),
    );
    specs
}

/// Every model the configured providers list within `deadline`, asked live
/// as `caudra models` does. A provider still answering at the deadline is
/// left out, so a slow server cannot hold its caller.
pub async fn listed_model_specs(policy: &ModelPolicy, deadline: Duration) -> Vec<String> {
    let mut specs = Vec::new();
    smol::future::or(
        fetch_all_models(policy, |batch| specs.extend(batch.models), None),
        async {
            smol::Timer::after(deadline).await;
        },
    )
    .await;
    specs
}

pub async fn fetch_all_models(
    policy: &ModelPolicy,
    mut on_ready: impl FnMut(ModelBatch),
    on_done: Option<Box<dyn FnOnce() + Send>>,
) {
    let (tx, rx) = flume::unbounded();
    let timeouts = Timeouts::default();

    for manifest in ManifestRegistry::builtins() {
        let slug = manifest.slug;
        let Ok(provider) = smol::unblock(move || provider_for_slug(slug, timeouts)).await else {
            warn!(provider = slug, "failed to create provider, skipping");
            continue;
        };
        let display_name = manifest.display_name;
        let tx = tx.clone();
        smol::spawn(async move {
            let batch = match provider.list_models().await {
                Ok(models) => {
                    let mut specs = register_listed_models(slug, models);
                    for spec in static_specs(manifest, Timestamp::now()) {
                        if !specs.contains(&spec) {
                            specs.push(spec);
                        }
                    }
                    ModelBatch {
                        models: specs,
                        warnings: Vec::new(),
                    }
                }
                Err(e) => {
                    let fallback = static_specs(manifest, Timestamp::now());
                    // A catalog-backed provider ships no static models, so
                    // promising a fallback it does not have would send the user
                    // looking for models that were never there.
                    let outcome = if fallback.is_empty() {
                        NO_FALLBACK_NOTE
                    } else {
                        STATIC_FALLBACK_NOTE
                    };
                    warn!(provider = slug, error = %e, outcome, "failed to list models");
                    ModelBatch {
                        models: fallback,
                        warnings: vec![format!("{display_name}: {e} ({outcome})")],
                    }
                }
            };
            let _ = tx.send_async(batch).await;
        })
        .detach();
    }

    for slug in dynamic::discovered_slugs() {
        let tx = tx.clone();
        let slug = slug.to_string();
        smol::spawn(async move {
            let static_fallback = |reason: String| {
                warn!(
                    slug,
                    error = reason,
                    "dynamic model listing failed, using static fallback"
                );
                ModelBatch {
                    models: dynamic::dynamic_model_specs_for(&slug),
                    warnings: vec![format!("{slug}: {reason} (using static fallback)")],
                }
            };
            let batch = match dynamic::create(&slug, timeouts, &crate::model_data::current()) {
                Ok(provider) => match provider.list_models().await {
                    Ok(models) => ModelBatch {
                        models: register_listed_models(&slug, models),
                        warnings: Vec::new(),
                    },
                    Err(e) => static_fallback(e.to_string()),
                },
                Err(e) => static_fallback(e.to_string()),
            };
            let _ = tx.send_async(batch).await;
        })
        .detach();
    }

    let tx_catalog = tx.clone();
    smol::spawn(async move {
        let catalog = smol::unblock(catalog_providers).await;
        for cat in catalog {
            if ProviderKind::from_str(&cat.slug).is_ok()
                || dynamic::base_for_slug(&cat.slug).is_some()
                || crate::providers::custom::base_kind(&cat.slug).is_some()
                || OPENCODE_FAMILY_SLUGS.contains(&cat.slug.as_str())
            {
                continue;
            }
            let slug = cat.slug;
            let Ok(provider) = provider_for_slug(&slug, timeouts) else {
                continue;
            };
            let Ok(models) = provider.list_models().await else {
                continue;
            };
            let _ = tx_catalog
                .send_async(ModelBatch {
                    models: register_listed_models(&slug, models),
                    warnings: Vec::new(),
                })
                .await;
        }
    })
    .detach();

    let custom_timeouts = timeouts;
    let tx_custom = tx.clone();
    smol::spawn(async move {
        let declared = crate::providers::custom::declared_model_specs();
        if !declared.is_empty() {
            let _ = tx_custom
                .send_async(ModelBatch {
                    models: declared,
                    warnings: Vec::new(),
                })
                .await;
        }
        let custom_specs =
            smol::unblock(move || crate::providers::custom::discover_models(custom_timeouts)).await;
        if !custom_specs.is_empty() {
            let _ = tx_custom
                .send_async(ModelBatch {
                    models: custom_specs,
                    warnings: Vec::new(),
                })
                .await;
        }
    })
    .detach();

    drop(tx);

    // Batches arrive from independent producers that can name the same model:
    // a providers.toml entry and the `/models` response that also lists it. The
    // picker must show it once, and only the first arrival can be the one kept
    // since callers render each batch as it lands.
    let mut seen = std::collections::HashSet::new();
    while let Ok(mut batch) = rx.recv_async().await {
        batch
            .models
            .retain(|spec| policy.allows(spec) && seen.insert(spec.clone()));
        on_ready(batch);
    }
    if let Some(done) = on_done {
        done();
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use caudra_config::providers::{ModelPurpose, Protocol, ProviderDef};
    use caudra_storage::StateClass;
    use caudra_storage::state::{self, SCOPE_GLOBAL, StateKey};
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::OutputControls;
    use crate::model::ModelPricing;
    use crate::model_registry::Binding;
    use crate::provider_accounts::resolved::test_support::api_key_provider_account;
    use crate::providers::test_support::sent_controls;

    const EVERY_CONTROL: &[&str] = &[CONTROL_SCHEMA, CONTROL_TEMPERATURE, CONTROL_SEED];
    const TEST_ACCOUNT: &str = "main";
    const TEST_KEY: &str = "test-key";
    const LISTED_ONCE: &str =
        "a model both declared and discovered must reach the picker once, not twice";
    const NAMED_SPEC: &str = "openai/gpt-5.6-terra";
    const SIGNED_OUT_SPEC: &str = "deepseek/deepseek-v4-pro";
    const FALLBACK_ENV: &str = "FALLBACK_KEY";
    const OWN_ENV: &str = "OWN_KEY";
    const LAST_DAY_OF_OPUS_5: &str = "2026-11-15T23:59:59Z";
    const OPUS_5_RETIRED: &str = "2026-11-16T00:00:00Z";
    const RETIRING_SPEC: &str = "copilot/claude-opus-5";
    const STAYING_SPEC: &str = "copilot/claude-opus-4.8";
    const RETIRED_LEAVES_THE_LIST: &str =
        "a model past its shutdown day must leave the static listing, and only that model";

    #[test_case(None, false, &[FALLBACK_ENV] ; "fallback")]
    #[test_case(Some("{env:OWN_KEY}"), false, &[OWN_ENV, FALLBACK_ENV] ; "named_then_fallback")]
    #[test_case(Some("sk-{env:OWN_KEY}"), false, &[FALLBACK_ENV] ; "partial_reference_names_none")]
    #[test_case(Some("sk-written"), false, &[FALLBACK_ENV] ; "written_key")]
    #[test_case(Some(""), false, &[] ; "disabled_reads_none")]
    #[test_case(Some("{file:key}"), true, &[] ; "unreadable_reads_no_fallback")]
    fn key_variables_put_the_named_one_first(
        api_key: Option<&str>,
        unreadable: bool,
        expected: &[&str],
    ) {
        let api_key = api_key.map(|text| ApiKeySetting::from(text.to_owned()));
        assert_eq!(
            key_env_vars(api_key.as_ref(), vec![FALLBACK_ENV.to_owned()], unreadable),
            expected
        );
    }

    #[test_case(None, &[CUSTOM_FALLBACK_ENV] ; "no_api_key")]
    #[test_case(Some("sk-written"), &[] ; "written_key")]
    #[test_case(Some("{env:OWN_KEY}"), &[] ; "named_variable")]
    #[test_case(Some("{file:key}"), &[] ; "file")]
    #[test_case(Some(""), &[] ; "disabled")]
    fn a_custom_provider_falls_back_only_without_an_api_key(
        api_key: Option<&str>,
        expected: &[&str],
    ) {
        let api_key = api_key.map(ApiKeySetting::from);
        assert_eq!(custom_fallback(CUSTOM_SLUG, api_key.as_ref()), expected);
    }

    #[test_case(LAST_DAY_OF_OPUS_5, true ; "listed_until_the_day")]
    #[test_case(OPUS_5_RETIRED, false    ; "gone_on_the_day")]
    fn a_static_listing_drops_a_retired_model(at: &str, listed: bool) {
        let manifest = ManifestRegistry::get(copilot::PUBLIC_SLUG).unwrap();
        let specs = static_specs(manifest, at.parse().unwrap());
        assert_eq!(
            specs.iter().any(|spec| spec == RETIRING_SPEC),
            listed,
            "{RETIRED_LEAVES_THE_LIST}"
        );
        assert!(
            specs.iter().any(|spec| spec == STAYING_SPEC),
            "{RETIRED_LEAVES_THE_LIST}"
        );
    }
    const DISCOVERED_SLUG: &str = "test-dynamic-model-registry";
    const TEST_MODEL: &str = "anthropic/claude-opus-4-8";
    const LEGACY_THINKING: StateKey = StateKey {
        name: "thinking.selected",
        class: StateClass::Persistent,
    };

    #[test_case("aperture/mistral/mistral-medium-latest", true, true ; "routed_vision")]
    #[test_case("aperture/mistral/ministral-14b-latest", false, false ; "routed_no_vision_or_thinking")]
    #[test_case("aperture/mistral/unknown-model", false, true ; "unknown_model_has_no_assumed_vision")]
    #[test_case("aperture/unknown/mistral-medium-latest", false, false ; "unknown_route_has_no_assumed_capabilities")]
    #[test_case("aperture/openai/gpt-6.1-sol", false, false ; "excluded_native_route")]
    #[test_case("mistral/ministral-14b-latest", false, false ; "direct_mistral")]
    #[test_case("zai/glm-5.2", false, true ; "direct_zai")]
    fn inspection_adjusts_bound_plan_metadata(spec: &str, vision: bool, thinking: bool) {
        let anchor = Model::from_spec(TEST_MODEL).unwrap();
        let binding = Binding::Exact(spec.into());
        let mut model = Model::resolve_binding(
            ModelPurpose::Plan,
            Some(&binding),
            &anchor,
            &ModelPolicy::default(),
        )
        .unwrap();

        if model.provider.as_ref() == "aperture" {
            assert!(!model.supports_vision());
        }
        adjust_model_for_inspection(&mut model);

        assert_eq!(model.spec(), spec);
        assert_eq!(model.supports_vision(), vision);
        assert_eq!(model.supports_thinking(), thinking);
    }

    const CUSTOM_SLUG: &str = "ninfer-4090";
    const CUSTOM_FALLBACK_ENV: &str = "NINFER_4090_API_KEY";
    const CUSTOM_NAME: &str = "Ninfer 4090";
    const CUSTOM_URL: &str = "http://localhost:9000/v1";
    const BUILTIN_SLUG: &str = "anthropic";
    const BUILTIN_NAME: &str = ProviderKind::Anthropic.display_name();
    const RENAMED_BUILTIN: &str = "Work Anthropic";

    fn named(display_name: Option<&str>) -> ProviderDef {
        ProviderDef {
            display_name: display_name.map(str::to_owned),
            protocol: Some(Protocol::Openai),
            base_url: Some(CUSTOM_URL.to_owned()),
            ..ProviderDef::default()
        }
    }

    #[test_case(CUSTOM_SLUG, Some(CUSTOM_NAME), CUSTOM_NAME ; "custom_over_an_openai_base")]
    #[test_case(CUSTOM_SLUG, None, CUSTOM_SLUG ; "unnamed_custom_shows_its_slug")]
    #[test_case(BUILTIN_SLUG, Some(RENAMED_BUILTIN), RENAMED_BUILTIN ; "builtin_override")]
    #[test_case(BUILTIN_SLUG, None, BUILTIN_NAME ; "builtin_own_name")]
    fn a_provider_shows_its_display_name(slug: &str, display_name: Option<&str>, expected: &str) {
        let mut config = ProvidersConfig::default();
        config.upsert(slug.to_owned(), named(display_name));

        assert_eq!(provider_display_name(slug, &config), expected);
    }

    #[test_case("openai/gpt-6.1-sol", Some("medium") ; "setup_model_gets_medium")]
    #[test_case("openai/gpt-5.5", None ; "previous_setup_model_is_unchanged")]
    #[test_case("openai/gpt-6-astra", None ; "best_model_is_unchanged")]
    #[test_case("copilot/gpt-6.1-sol", None ; "other_provider_is_unchanged")]
    #[test_case(TEST_MODEL, None ; "unrelated_model_is_unchanged")]
    fn setup_thinking_seeds_only_the_setup_model(model_spec: &str, expected: Option<&str>) {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());

        seed_setup_thinking(&storage, model_spec);
        seed_setup_thinking(&storage, model_spec);

        assert_eq!(
            thinking::read(&storage, model_spec),
            expected.map(|level| StoredThinking::Effort {
                level: level.into()
            })
        );
        if model_spec != SETUP_MODEL_SPEC {
            assert_eq!(thinking::read(&storage, SETUP_MODEL_SPEC), None);
        }
    }

    #[test_case(StoredThinking::Off, false ; "saved_off")]
    #[test_case(StoredThinking::Effort { level: "high".into() }, false ; "saved_high")]
    #[test_case(StoredThinking::Off, true ; "legacy_off")]
    #[test_case(StoredThinking::Effort { level: "high".into() }, true ; "legacy_high")]
    #[test_case(StoredThinking::Adaptive, true ; "legacy_adaptive")]
    fn setup_thinking_preserves_saved_choices(saved: StoredThinking, legacy: bool) {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        if legacy {
            state::set(&storage, SCOPE_GLOBAL, LEGACY_THINKING, &saved).unwrap();
        } else {
            thinking::persist(&storage, SETUP_MODEL_SPEC, &saved);
        }

        seed_setup_thinking(&storage, SETUP_MODEL_SPEC);

        assert_eq!(thinking::read(&storage, SETUP_MODEL_SPEC), Some(saved));
        if legacy {
            state::delete(&storage, SCOPE_GLOBAL, LEGACY_THINKING).unwrap();
            assert_eq!(thinking::read(&storage, SETUP_MODEL_SPEC), None);
        }
    }

    /// A provider that can only send, as every provider is until it learns to
    /// describe its body.
    struct SendOnly;

    impl Provider for SendOnly {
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
            Box::pin(pending())
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(pending())
        }
    }

    #[test_case(&SendOnly, NO_WIRE_BODY ; "a_provider_without_a_builder_says_so")]
    #[test_case(&UnconfiguredProvider, NOT_CONFIGURED ; "no_provider_asks_for_a_login")]
    fn wire_request_refuses_what_it_cannot_build(provider: &dyn Provider, expected: &str) {
        let model = Model::from_spec(TEST_MODEL).unwrap();
        let error = provider
            .wire_request(
                &model,
                &[],
                "",
                &Value::Null,
                &RequestOptions::default(),
                None,
            )
            .unwrap_err();
        assert!(matches!(error, AgentError::Config { message } if message == expected));
    }

    #[test_case(OutputControls { schema: Some(Value::Null), ..OutputControls::default() }, CONTROL_SCHEMA ; "schema")]
    #[test_case(OutputControls { temperature: Some(1.into()), ..OutputControls::default() }, CONTROL_TEMPERATURE ; "temperature")]
    #[test_case(OutputControls { seed: Some(1), ..OutputControls::default() }, CONTROL_SEED ; "seed")]
    fn a_provider_refuses_controls_it_never_learned(controls: OutputControls, control: &str) {
        let model = Model::from_spec(TEST_MODEL).unwrap();
        let opts = RequestOptions {
            output: Some(Arc::new(controls)),
            ..RequestOptions::default()
        };
        assert_eq!(
            SendOnly.refuses(&model, &opts),
            Some(refusal(&model, control, NOT_SENT))
        );
        assert_eq!(SendOnly.refuses(&model, &RequestOptions::default()), None);
    }

    #[test_case("google/gemini-4-argon", EVERY_CONTROL ; "google")]
    #[test_case("mistral/mistral-medium-latest", EVERY_CONTROL ; "mistral")]
    #[test_case("synthetic/hf:moonshotai/Kimi-K3", EVERY_CONTROL ; "synthetic")]
    #[test_case("tensorx/z-ai/glm-5.2", EVERY_CONTROL ; "tensorx")]
    #[test_case("xai/grok-4.7", EVERY_CONTROL ; "xai")]
    #[test_case("openrouter/openai/gpt-5.5", EVERY_CONTROL ; "openrouter")]
    #[test_case("ollama/qwen3", EVERY_CONTROL ; "ollama")]
    #[test_case("deepseek/deepseek-flash", &[] ; "deepseek_takes_no_schema")]
    #[test_case("zai/glm-5.3", &[] ; "zai_ignores_a_schema")]
    fn controls_are_sent_or_refused(spec: &str, sent: &[&str]) {
        let model = Model::from_spec(spec).unwrap();
        let slug = model.provider.as_ref();
        let provider = ProviderKind::from_str(slug)
            .unwrap()
            .create(
                &api_key_provider_account(slug, TEST_ACCOUNT, TEST_KEY),
                Timeouts::default(),
            )
            .unwrap();

        assert_eq!(sent_controls(provider.as_ref(), &model), sent);
    }

    /// A `providers.toml` entry and the `/models` response that also lists it
    /// arrive as separate batches, so only the merge point can tell they are
    /// the same model.
    #[test]
    fn duplicate_specs_across_batches_are_listed_once() {
        let batches = [
            vec!["local/qwen".to_string(), "local/other".to_string()],
            vec!["local/qwen".to_string()],
        ];
        let mut seen = std::collections::HashSet::new();
        let listed: Vec<String> = batches
            .into_iter()
            .flat_map(|batch| {
                batch
                    .into_iter()
                    .filter(|spec| seen.insert(spec.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();

        assert_eq!(listed, ["local/qwen", "local/other"], "{LISTED_ONCE}");
    }

    #[test]
    fn listed_models_are_registered_under_the_routing_slug() {
        let specs = register_listed_models(
            DISCOVERED_SLUG,
            vec![
                ModelInfo {
                    context_window: Some(64_000),
                    pricing: Some(ModelPricing {
                        input: 2.0,
                        output: 3.0,
                        ..ModelPricing::ZERO
                    }),
                    ..ModelInfo::id_only("dear".into())
                },
                ModelInfo {
                    context_window: Some(128_000),
                    pricing: Some(ModelPricing {
                        input: 0.5,
                        output: 1.0,
                        ..ModelPricing::ZERO
                    }),
                    ..ModelInfo::id_only("cheap".into())
                },
            ],
        );

        assert_eq!(
            specs,
            [
                format!("{DISCOVERED_SLUG}/dear"),
                format!("{DISCOVERED_SLUG}/cheap")
            ]
        );
        assert_eq!(
            crate::model_registry::cheapest_known(DISCOVERED_SLUG).as_deref(),
            Some("cheap")
        );
        assert_eq!(
            crate::model_registry::discovered(DISCOVERED_SLUG, "cheap")
                .and_then(|model| model.context_window),
            Some(128_000)
        );
    }

    fn policy(allowed: &[&str], excluded: &[&str]) -> ModelPolicy {
        ModelPolicy::new(
            &allowed
                .iter()
                .map(|pattern| (*pattern).into())
                .collect::<Vec<_>>(),
            &excluded
                .iter()
                .map(|pattern| (*pattern).into())
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    #[test]
    fn available_specs_apply_model_policy() {
        unsafe { std::env::set_var("OPENAI_API_KEY", "sk-test-model-policy") };
        let policy = policy(&["openai/*"], &["*/gpt-5.6-terra"]);

        let specs = available_model_specs(&policy);
        unsafe { std::env::remove_var("OPENAI_API_KEY") };

        assert!(!specs.is_empty());
        assert!(specs.iter().all(|spec| spec.starts_with("openai/")));
        assert!(!specs.iter().any(|spec| spec == "openai/gpt-5.6-terra"));
    }

    /// The space blocks the default and the small model of the only provider
    /// that is signed in.
    #[test_case(&[SIGNED_OUT_SPEC, NAMED_SPEC], Some(NAMED_SPEC) ; "a_name")]
    #[test_case(&["openai/gpt-5.6-terr?"], None ; "a_pattern")]
    fn a_run_opens_on_a_model_that_the_space_names(only: &[&str], expected: Option<&str>) {
        unsafe {
            std::env::set_var("OPENAI_API_KEY", "sk-test-model-policy");
            std::env::remove_var("DEEPSEEK_API_KEY");
        }
        let limits = json!({"models": {"chat": {"only": only}}});
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached()
            .with_limits("scout", limits)
            .unwrap();

        let model = available_default(&policy(&[], &[]).within(&space));
        unsafe { std::env::remove_var("OPENAI_API_KEY") };

        assert_eq!(model.map(|model| model.spec()).as_deref(), expected);
    }

    #[test]
    fn provider_for_slug_unknown_returns_error() {
        let result = provider_for_slug("nonexistent-provider-xyz", Timeouts::default());
        match result {
            Err(e) => {
                let msg = format!("{e}");
                assert!(
                    msg.contains("unknown provider"),
                    "expected 'unknown provider' message, got: {msg}"
                );
            }
            Ok(_) => panic!("expected error for unknown provider"),
        }
    }
}
