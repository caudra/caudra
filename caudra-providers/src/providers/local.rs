use std::sync::{Arc, Mutex};

use flume::Sender;
use futures::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use caudra_config::providers::Protocol;

use crate::model::Model;
use crate::provider::{BoxFuture, Provider, WireRequest};
use crate::provider_accounts::ResolvedProviderAccount;
use crate::{AgentError, CacheKey, Message, ProviderEvent, RequestOptions, StreamResponse};

use super::ResolvedAuth;
use super::openai::responses;
use super::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider, apply_output_controls};

pub(crate) struct LocalEndpointConfig {
    pub slug: &'static str,
    pub display_name: &'static str,
    pub host_env: &'static str,
    pub api_key_env: &'static str,
    pub default_host: &'static str,
    pub default_model: &'static str,
    pub cloud_fallback_url: Option<&'static str>,
    pub discovery_mode: DiscoveryMode,
    pub compat: OpenAiCompatConfig,
    pub thinking_budget_field: bool,
}

fn resolve_protocol_for_local(slug: &str) -> Option<Protocol> {
    caudra_config::providers::resolve_protocol(
        slug,
        caudra_config::providers::ProvidersConfig::load().get(slug),
    )
}

pub(crate) struct LocalEndpoint {
    compat: OpenAiCompatProvider,
    auth: Arc<Mutex<ResolvedAuth>>,
    system_prefix: Option<String>,
    thinking_budget_field: bool,
    discovery_mode: DiscoveryMode,
    protocol: Option<Protocol>,
}

impl LocalEndpoint {
    pub fn new(
        cfg: &'static LocalEndpointConfig,
        provider_account: &ResolvedProviderAccount,
        timeouts: super::Timeouts,
    ) -> Result<Self, AgentError> {
        let host = caudra_config::providers::ProvidersConfig::load()
            .get(cfg.slug)
            .and_then(|d| d.base_url.clone())
            .or_else(|| std::env::var(cfg.host_env).ok());
        Self::build(
            cfg,
            timeouts,
            provider_account.optional_api_key(),
            host,
            resolve_protocol_for_local(cfg.slug),
        )
    }

    pub(crate) fn with_auth(
        cfg: &'static LocalEndpointConfig,
        auth: Arc<Mutex<ResolvedAuth>>,
        timeouts: super::Timeouts,
    ) -> Self {
        Self {
            compat: OpenAiCompatProvider::new(&cfg.compat, timeouts),
            auth,
            system_prefix: None,
            thinking_budget_field: cfg.thinking_budget_field,
            discovery_mode: cfg.discovery_mode,
            protocol: resolve_protocol_for_local(cfg.slug),
        }
    }

    pub(crate) fn with_system_prefix(mut self, prefix: Option<String>) -> Self {
        self.system_prefix = prefix;
        self
    }

    fn build(
        cfg: &'static LocalEndpointConfig,
        timeouts: super::Timeouts,
        api_key: Option<&str>,
        host: Option<String>,
        protocol: Option<Protocol>,
    ) -> Result<Self, AgentError> {
        let base_url = match host {
            Some(h) => format!("{h}/v1"),
            None if api_key.is_some() && cfg.cloud_fallback_url.is_some() => {
                cfg.cloud_fallback_url.unwrap().to_string()
            }
            None => {
                return Err(AgentError::Config {
                    message: format!("{} not set", cfg.host_env),
                });
            }
        };
        let headers = match api_key {
            Some(key) => vec![("authorization".into(), format!("Bearer {key}"))],
            None => Vec::new(),
        };
        let compat_config = &cfg.compat;
        Ok(Self {
            compat: OpenAiCompatProvider::new(compat_config, timeouts),
            auth: Arc::new(Mutex::new(ResolvedAuth {
                base_url: Some(base_url),
                headers,
            })),
            system_prefix: None,
            thinking_budget_field: cfg.thinking_budget_field,
            discovery_mode: cfg.discovery_mode,
            protocol,
        })
    }

    /// What one turn posts with `auth`, for the send and the dry run alike.
    fn request(
        &self,
        auth: &ResolvedAuth,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
    ) -> Result<WireRequest, AgentError> {
        let mut buf = String::new();
        let system = super::with_prefix(&self.system_prefix, system, &mut buf);

        if matches!(self.protocol, Some(Protocol::OpenaiResponses)) {
            let mut body = responses::build_body(model, messages, system, tools);
            body[RETURN_PROGRESS] = Value::Bool(true);
            // TODO: wire thinking budget into responses API when llama.cpp supports it
            responses::apply_output_controls(&mut body, opts);
            return Ok(WireRequest::post(responses::responses_url(auth)?, body));
        }

        let mut body = self.compat.build_body(model, messages, system, tools);
        if self.thinking_budget_field {
            opts.thinking.apply_local_thinking(&mut body, model);
        }
        if matches!(self.discovery_mode, DiscoveryMode::LlamaCpp) {
            body[RETURN_PROGRESS] = Value::Bool(true);
        }
        apply_output_controls(&mut body, opts);
        Ok(WireRequest::post(self.compat.chat_url(auth), body))
    }
}

impl Provider for LocalEndpoint {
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
            let auth = self.auth.lock().unwrap().clone();
            let wire = self.request(&auth, model, messages, system, tools, &opts)?;

            if matches!(self.protocol, Some(Protocol::OpenaiResponses)) {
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
        matches!(self.protocol, Some(Protocol::OpenaiResponses))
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
        _cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        let auth = self.auth.lock().unwrap().clone();
        self.request(&auth, model, messages, system, tools, opts)
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<crate::model::ModelInfo>, AgentError>> {
        Box::pin(async move {
            let auth = self.auth.lock().unwrap().clone();
            match self.discovery_mode {
                DiscoveryMode::None => self.compat.do_list_models(&auth).await,
                DiscoveryMode::LlamaCpp => self.discover_llamacpp_models(&auth).await,
                DiscoveryMode::Ollama => self.discover_ollama_models(&auth).await,
            }
        })
    }

    fn reasoning_transport(&self, _model: &Model) -> crate::ReasoningTransport {
        if matches!(self.protocol, Some(Protocol::OpenaiResponses)) {
            crate::ReasoningTransport::OpenAiResponses
        } else {
            crate::ReasoningTransport::Other
        }
    }
}

const RETURN_PROGRESS: &str = "return_progress";
const LLAMACPP_DEFAULT_CTX: u32 = 128_000;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum DiscoveryMode {
    #[default]
    None,
    LlamaCpp,
    Ollama,
}

enum ServerMode {
    Router,
    Single,
    Legacy,
}

#[derive(Deserialize)]
struct LlamaCppModelsResponse {
    #[serde(default)]
    data: Vec<LlamaCppModelData>,
}

#[derive(Deserialize)]
struct LlamaCppModelData {
    id: String,
    #[serde(default)]
    meta: Option<LlamaCppMeta>,
    #[serde(default)]
    status: Option<LlamaCppStatus>,
    #[serde(default)]
    max_model_len: Option<u32>,
    #[serde(default)]
    architecture: Option<LlamaCppArchitecture>,
}

#[derive(Deserialize)]
struct LlamaCppArchitecture {
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    output_modalities: Vec<String>,
}

#[derive(Deserialize)]
struct LlamaCppMeta {
    #[serde(default)]
    n_ctx: u32,
}

#[derive(Deserialize)]
struct LlamaCppStatus {
    #[serde(default)]
    args: Vec<String>,
}

impl LocalEndpoint {
    async fn discover_llamacpp_models(
        &self,
        auth: &ResolvedAuth,
    ) -> Result<Vec<crate::model::ModelInfo>, AgentError> {
        let base = auth
            .base_url
            .as_deref()
            .unwrap_or(self.compat.config().base_url);
        let root = base.strip_suffix("/v1").unwrap_or(base);

        let props: serde_json::Value = serde_json::from_str(
            &self
                .compat
                .get_text(auth, &format!("{root}/props?autoload=false"))
                .await?,
        )?;

        let models_text = self
            .compat
            .get_text(auth, &format!("{root}/v1/models"))
            .await?;
        let body: LlamaCppModelsResponse = serde_json::from_str(&models_text)?;

        let mode = if props["role"].as_str() == Some("router") {
            ServerMode::Router
        } else if body.data.first().is_some_and(|m| m.max_model_len.is_some()) {
            ServerMode::Legacy
        } else {
            ServerMode::Single
        };

        let props_n_ctx = props["n_ctx"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);

        let props_vision = llamacpp_props_vision(&props, &mode);

        let mut models: Vec<crate::model::ModelInfo> = body
            .data
            .into_iter()
            .filter_map(|m| {
                let arch = m.architecture.as_ref();
                let has_text_input = arch
                    .map(|a| a.input_modalities.iter().any(|m| m == "text"))
                    .unwrap_or(true);
                let has_text_output = arch
                    .map(|a| a.output_modalities.iter().any(|m| m == "text"))
                    .unwrap_or(true);
                if !has_text_input || !has_text_output {
                    return None;
                }
                let context_window = llamacpp_extract_ctx_from_model(&m, &mode, props_n_ctx);
                let supports_vision = arch
                    .map(|a| a.input_modalities.iter().any(|m| m == "image"))
                    .or(props_vision);
                Some(crate::model::ModelInfo {
                    id: m.id,
                    context_window: Some(context_window),
                    window_excludes_output: false,
                    max_output_tokens: None,
                    pricing: Some(crate::model::ModelPricing::ZERO),
                    supports_thinking: None,
                    supports_vision,
                    reasoning_options: None,
                    provider_info: None,
                })
            })
            .collect();
        models.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(models)
    }
}

fn llamacpp_extract_ctx_from_model(
    model: &LlamaCppModelData,
    mode: &ServerMode,
    props_n_ctx: u32,
) -> u32 {
    match mode {
        ServerMode::Router => {
            if let Some(ctx) = model
                .meta
                .as_ref()
                .and_then(|m| (m.n_ctx > 0).then_some(m.n_ctx))
            {
                return ctx;
            }
            if let Some(args) = model.status.as_ref().map(|s| &s.args) {
                if let Some(ctx) = llamacpp_extract_ctx_arg(args, "--ctx-size") {
                    return ctx;
                }
                if let Some(ctx) = llamacpp_extract_ctx_arg(args, "--fit-ctx") {
                    return ctx;
                }
            }
            LLAMACPP_DEFAULT_CTX
        }
        ServerMode::Single => model
            .meta
            .as_ref()
            .and_then(|m| (m.n_ctx > 0).then_some(m.n_ctx))
            .unwrap_or(LLAMACPP_DEFAULT_CTX),
        ServerMode::Legacy => model
            .max_model_len
            .filter(|&v| v > 0)
            .or_else(|| (props_n_ctx > 0).then_some(props_n_ctx))
            .unwrap_or(LLAMACPP_DEFAULT_CTX),
    }
}

fn llamacpp_extract_ctx_arg(args: &[String], flag: &str) -> Option<u32> {
    let idx = args.iter().position(|a| a == flag)?;
    args.get(idx + 1)?.parse().ok()
}

fn llamacpp_props_vision(props: &Value, mode: &ServerMode) -> Option<bool> {
    match mode {
        // router props describe the router, not the individual models it serves
        ServerMode::Router => None,
        ServerMode::Single | ServerMode::Legacy => {
            props.pointer("/modalities/vision").and_then(Value::as_bool)
        }
    }
}

// Ollama model discovery via POST /api/show

#[derive(Deserialize)]
struct OllamaModelsResponse {
    #[serde(default)]
    data: Vec<OllamaModelData>,
}

#[derive(Deserialize)]
struct OllamaModelData {
    id: String,
}

#[derive(Deserialize)]
struct OllamaShowResponse {
    #[serde(default)]
    parameters: Option<String>,
    #[serde(default)]
    model_info: Option<serde_json::Map<String, Value>>,
}

impl LocalEndpoint {
    async fn discover_ollama_models(
        &self,
        auth: &ResolvedAuth,
    ) -> Result<Vec<crate::model::ModelInfo>, AgentError> {
        let base = auth
            .base_url
            .as_deref()
            .unwrap_or(self.compat.config().base_url);
        let root = base.strip_suffix("/v1").unwrap_or(base);

        let models_text = self
            .compat
            .get_text(auth, &format!("{root}/v1/models"))
            .await?;
        let body: OllamaModelsResponse = serde_json::from_str(&models_text)?;

        let compat = &self.compat;
        let futures: Vec<_> = body
            .data
            .iter()
            .map(|m| ollama_fetch_details(compat, auth, root, &m.id))
            .collect();
        let details = join_all(futures).await;

        let mut models: Vec<crate::model::ModelInfo> = body
            .data
            .into_iter()
            .zip(details)
            .map(|(m, (context_window, info))| crate::model::ModelInfo {
                id: m.id,
                context_window,
                window_excludes_output: false,
                max_output_tokens: None,
                pricing: Some(crate::model::ModelPricing::ZERO),
                supports_thinking: None,
                supports_vision: None,
                reasoning_options: None,
                provider_info: Some(Arc::new(info)),
            })
            .collect();
        models.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(models)
    }
}

/// What one `/api/show` call tells us about a local model. Parameter count
/// rides along because the call is already being made for the context window,
/// and a local endpoint prices everything at zero, so size is the only cheapness
/// signal the Fast slot has to go on.
#[derive(Debug, Default, Clone, Copy)]
pub struct OllamaModelInfo {
    pub parameter_count: Option<u64>,
}

async fn ollama_fetch_details(
    compat: &OpenAiCompatProvider,
    auth: &ResolvedAuth,
    root: &str,
    model_id: &str,
) -> (Option<u32>, OllamaModelInfo) {
    let show = ollama_show(compat, auth, root, model_id).await;
    let Some(show) = show else {
        return (None, OllamaModelInfo::default());
    };
    let context_window = show
        .model_info
        .as_ref()
        .and_then(ollama_extract_context_length)
        .or_else(|| show.parameters.as_deref().and_then(ollama_extract_num_ctx));
    let parameter_count = show
        .model_info
        .as_ref()
        .and_then(ollama_extract_parameter_count);
    (context_window, OllamaModelInfo { parameter_count })
}

async fn ollama_show(
    compat: &OpenAiCompatProvider,
    auth: &ResolvedAuth,
    root: &str,
    model_id: &str,
) -> Option<OllamaShowResponse> {
    let show_url = format!("{root}/api/show");
    let body = json!({"model": model_id});
    let json_body = serde_json::to_vec(&body).ok()?;

    let text = match compat
        .post_text(auth, &show_url, "application/json", &json_body)
        .await
    {
        Ok(t) => t,
        Err(e) => {
            warn!(model = model_id, error = %e, "Ollama POST /api/show failed");
            return None;
        }
    };
    match serde_json::from_str(&text) {
        Ok(show) => Some(show),
        Err(e) => {
            warn!(model = model_id, error = %e, "Failed to parse Ollama /api/show response");
            None
        }
    }
}

fn ollama_extract_parameter_count(info: &serde_json::Map<String, Value>) -> Option<u64> {
    info.iter()
        .find(|(k, _)| k.ends_with("parameter_count"))
        .and_then(|(_, v)| v.as_u64())
        .filter(|count| *count > 0)
}

fn ollama_extract_context_length(info: &serde_json::Map<String, Value>) -> Option<u32> {
    info.iter()
        .find(|(k, _)| k.ends_with(".context_length"))
        .and_then(|(_, v)| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| {
            info.iter()
                .find(|(k, _)| *k == "context_length")
                .and_then(|(_, v)| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
        })
}

fn ollama_extract_num_ctx(params: &str) -> Option<u32> {
    for line in params.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("num_ctx ")
            && let Ok(ctx) = value.trim().parse::<u32>()
            && ctx > 0
        {
            return Some(ctx);
        }
    }
    None
}

pub(crate) const OLLAMA: LocalEndpointConfig = LocalEndpointConfig {
    slug: "ollama",
    display_name: "Ollama",
    host_env: "OLLAMA_HOST",
    api_key_env: "OLLAMA_API_KEY",
    default_host: "http://localhost:11434",
    default_model: "ollama/qwen3",
    cloud_fallback_url: Some("https://ollama.com/v1"),
    discovery_mode: DiscoveryMode::Ollama,
    compat: OpenAiCompatConfig {
        slug: "ollama",
        base_url: "http://localhost:11434/v1",
        max_tokens_field: "max_tokens",
        include_stream_usage: true,
        provider_name: "Ollama",
    },
    thinking_budget_field: false,
};

pub(crate) const LLAMACPP: LocalEndpointConfig = LocalEndpointConfig {
    slug: "llama-cpp",
    display_name: "LlamaCpp",
    host_env: "LLAMA_CPP_HOST",
    api_key_env: "LLAMA_CPP_API_KEY",
    default_host: "http://localhost:8080",
    default_model: "llama-cpp/default",
    cloud_fallback_url: None,
    discovery_mode: DiscoveryMode::LlamaCpp,
    compat: OpenAiCompatConfig {
        slug: "llama-cpp",
        base_url: "http://localhost:8080/v1",
        max_tokens_field: "max_tokens",
        include_stream_usage: true,
        provider_name: "LlamaCpp",
    },
    thinking_budget_field: true,
};

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::provider::{CONTROL_SCHEMA, CONTROL_SEED, CONTROL_TEMPERATURE};
    use crate::providers::openai::responses::RESPONSES_PATH;
    use crate::providers::openai_compat::CHAT_COMPLETIONS_PATH;
    use crate::providers::test_support::{CREDENTIAL_IN_URL, sent_controls};

    const TEST_TIMEOUTS: super::super::Timeouts = super::super::Timeouts {
        connect: std::time::Duration::from_secs(10),
        stream: std::time::Duration::from_secs(300),
    };
    const TEST_HOST: &str = "http://local:1234";
    const TEST_BASE_URL: &str = "http://local:1234/v1";
    const TEST_API_KEY: &str = "local-api-key";

    #[test_case(None, CHAT_COMPLETIONS_PATH ; "chat_completions_by_default")]
    #[test_case(Some(Protocol::OpenaiResponses), RESPONSES_PATH ; "responses_when_declared")]
    fn wire_request_posts_where_the_send_does(protocol: Option<Protocol>, path: &str) {
        let endpoint = LocalEndpoint::build(
            &LLAMACPP,
            TEST_TIMEOUTS,
            Some(TEST_API_KEY),
            Some(TEST_HOST.into()),
            protocol,
        )
        .unwrap();
        let model = Model::from_spec(LLAMACPP.default_model).unwrap();

        let wire = endpoint
            .wire_request(
                &model,
                &[],
                "",
                &Value::Null,
                &RequestOptions::default(),
                None,
            )
            .unwrap();

        assert_eq!(wire.url, format!("{TEST_BASE_URL}{path}"));
        assert!(!wire.url.contains(TEST_API_KEY), "{CREDENTIAL_IN_URL}");
    }

    #[test_case(None, &[CONTROL_SCHEMA, CONTROL_TEMPERATURE, CONTROL_SEED] ; "chat_completions")]
    #[test_case(Some(Protocol::OpenaiResponses), &[CONTROL_SCHEMA, CONTROL_TEMPERATURE] ; "responses_has_no_seed")]
    fn controls_are_sent_or_refused(protocol: Option<Protocol>, sent: &[&str]) {
        let endpoint = LocalEndpoint::build(
            &LLAMACPP,
            TEST_TIMEOUTS,
            None,
            Some(TEST_HOST.into()),
            protocol,
        )
        .unwrap();
        let model = Model::from_spec(LLAMACPP.default_model).unwrap();

        assert_eq!(sent_controls(&endpoint, &model), sent);
    }

    #[test_case(&LLAMACPP, None, Some(true) ; "llama_cpp_chat_completions")]
    #[test_case(&LLAMACPP, Some(Protocol::OpenaiResponses), Some(true) ; "llama_cpp_responses")]
    #[test_case(&OLLAMA, None, None ; "ollama_chat_completions")]
    fn only_llama_cpp_is_asked_for_prompt_progress(
        config: &'static LocalEndpointConfig,
        protocol: Option<Protocol>,
        asked: Option<bool>,
    ) {
        let endpoint = LocalEndpoint::build(
            config,
            TEST_TIMEOUTS,
            None,
            Some(TEST_HOST.into()),
            protocol,
        )
        .unwrap();
        let model = Model::from_spec(config.default_model).unwrap();

        let wire = endpoint
            .wire_request(
                &model,
                &[],
                "",
                &Value::Null,
                &RequestOptions::default(),
                None,
            )
            .unwrap();

        assert_eq!(
            wire.body.get(RETURN_PROGRESS).and_then(Value::as_bool),
            asked
        );
    }

    #[test]
    fn from_env_without_host_or_api_key_errors() {
        match LocalEndpoint::build(&OLLAMA, TEST_TIMEOUTS, None, None, None) {
            Err(AgentError::Config { message }) => {
                assert_eq!(message, "OLLAMA_HOST not set");
            }
            other => panic!("expected Config error, got {:?}", other.err()),
        }
    }

    #[test]
    fn from_env_with_host_builds_auth() {
        let ep = LocalEndpoint::build(
            &OLLAMA,
            TEST_TIMEOUTS,
            None,
            Some("http://x:1234".into()),
            None,
        )
        .unwrap();
        let auth = ep.auth.lock().unwrap();
        assert_eq!(auth.base_url.as_deref(), Some("http://x:1234/v1"));
        assert!(auth.headers.is_empty());
    }

    #[test]
    fn from_env_with_api_key_uses_cloud_for_ollama() {
        let ep =
            LocalEndpoint::build(&OLLAMA, TEST_TIMEOUTS, Some(TEST_API_KEY), None, None).unwrap();
        let auth = ep.auth.lock().unwrap();
        assert_eq!(auth.base_url.as_deref(), Some("https://ollama.com/v1"));
        assert_eq!(auth.headers.len(), 1);
        assert_eq!(auth.headers[0].1, format!("Bearer {TEST_API_KEY}"));
    }

    #[test]
    fn from_env_both_host_and_api_key_uses_host_with_auth() {
        let ep = LocalEndpoint::build(
            &OLLAMA,
            TEST_TIMEOUTS,
            Some(TEST_API_KEY),
            Some("http://local:1234".into()),
            None,
        )
        .unwrap();
        let auth = ep.auth.lock().unwrap();
        assert_eq!(auth.base_url.as_deref(), Some("http://local:1234/v1"));
        assert_eq!(auth.headers.len(), 1);
        assert_eq!(auth.headers[0].1, format!("Bearer {TEST_API_KEY}"));
    }

    #[test]
    fn llamacpp_without_host_errors() {
        match LocalEndpoint::build(&LLAMACPP, TEST_TIMEOUTS, None, None, None) {
            Err(AgentError::Config { message }) => {
                assert_eq!(message, "LLAMA_CPP_HOST not set");
            }
            other => panic!("expected Config error, got {:?}", other.err()),
        }
    }

    #[test]
    fn llamacpp_with_host_builds_auth() {
        let ep = LocalEndpoint::build(
            &LLAMACPP,
            TEST_TIMEOUTS,
            None,
            Some("http://x:1234".into()),
            None,
        )
        .unwrap();
        let auth = ep.auth.lock().unwrap();
        assert_eq!(auth.base_url.as_deref(), Some("http://x:1234/v1"));
        assert!(auth.headers.is_empty());
    }

    #[test]
    fn llamacpp_no_cloud_fallback() {
        match LocalEndpoint::build(&LLAMACPP, TEST_TIMEOUTS, Some(TEST_API_KEY), None, None) {
            Err(AgentError::Config { message }) => {
                assert_eq!(message, "LLAMA_CPP_HOST not set");
            }
            other => panic!("expected Config error, got {:?}", other.err()),
        }
    }

    #[test]
    fn ollama_uses_ollama_discovery() {
        let ep = LocalEndpoint::build(
            &OLLAMA,
            TEST_TIMEOUTS,
            None,
            Some("http://x:1234".into()),
            None,
        )
        .unwrap();
        assert!(matches!(ep.discovery_mode, DiscoveryMode::Ollama));
    }

    #[test]
    fn llamacpp_uses_llamacpp_discovery() {
        let ep = LocalEndpoint::build(
            &LLAMACPP,
            TEST_TIMEOUTS,
            None,
            Some("http://x:1234".into()),
            None,
        )
        .unwrap();
        assert!(matches!(ep.discovery_mode, DiscoveryMode::LlamaCpp));
    }

    mod extract_ctx {
        use super::super::*;

        fn model_with_meta(n_ctx: u32) -> LlamaCppModelData {
            LlamaCppModelData {
                id: "test".into(),
                meta: Some(LlamaCppMeta { n_ctx }),
                status: None,
                max_model_len: None,
                architecture: None,
            }
        }

        fn model_with_status(args: Vec<String>) -> LlamaCppModelData {
            LlamaCppModelData {
                id: "test".into(),
                meta: None,
                status: Some(LlamaCppStatus { args }),
                max_model_len: None,
                architecture: None,
            }
        }

        fn model_with_max_model_len(v: u32) -> LlamaCppModelData {
            LlamaCppModelData {
                id: "test".into(),
                meta: None,
                status: None,
                max_model_len: Some(v),
                architecture: None,
            }
        }

        fn model_empty() -> LlamaCppModelData {
            LlamaCppModelData {
                id: "test".into(),
                meta: None,
                status: None,
                max_model_len: None,
                architecture: None,
            }
        }

        #[test]
        fn router_mode_uses_meta_n_ctx() {
            let model = model_with_meta(32768);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Router, 0),
                32768
            );
        }

        #[test]
        fn router_mode_falls_back_to_ctx_size_arg() {
            let model = model_with_status(vec![
                "--model".into(),
                "foo.gguf".into(),
                "--ctx-size".into(),
                "16384".into(),
            ]);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Router, 0),
                16384
            );
        }

        #[test]
        fn router_mode_falls_back_to_fit_ctx_arg() {
            let model = model_with_status(vec![
                "--model".into(),
                "foo.gguf".into(),
                "--fit-ctx".into(),
                "24000".into(),
            ]);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Router, 0),
                24000
            );
        }

        #[test]
        fn router_mode_prefers_ctx_size_over_fit_ctx() {
            let model = model_with_status(vec![
                "--ctx-size".into(),
                "8192".into(),
                "--fit-ctx".into(),
                "16384".into(),
            ]);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Router, 0),
                8192
            );
        }

        #[test]
        fn router_mode_prefers_meta_over_args() {
            let mut model = model_with_meta(4096);
            model.status = Some(LlamaCppStatus {
                args: vec!["--ctx-size".into(), "65536".into()],
            });
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Router, 0),
                4096
            );
        }

        #[test]
        fn router_mode_defaults_when_no_info() {
            let model = model_empty();
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Router, 0),
                LLAMACPP_DEFAULT_CTX
            );
        }

        #[test]
        fn single_mode_uses_meta_n_ctx() {
            let model = model_with_meta(131072);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Single, 0),
                131072
            );
        }

        #[test]
        fn single_mode_defaults_when_no_meta() {
            let model = model_empty();
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Single, 0),
                LLAMACPP_DEFAULT_CTX
            );
        }

        #[test]
        fn legacy_mode_uses_max_model_len() {
            let model = model_with_max_model_len(4096);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Legacy, 0),
                4096
            );
        }

        #[test]
        fn legacy_mode_falls_back_to_props_n_ctx() {
            let model = model_empty();
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Legacy, 8192),
                8192
            );
        }

        #[test]
        fn legacy_mode_prefers_max_model_len_over_props_n_ctx() {
            let model = model_with_max_model_len(2048);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Legacy, 8192),
                2048
            );
        }

        #[test]
        fn legacy_mode_ignores_zero_max_model_len() {
            let model = model_with_max_model_len(0);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Legacy, 4096),
                4096
            );
        }

        #[test]
        fn legacy_mode_defaults_when_no_info() {
            let model = model_empty();
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Legacy, 0),
                LLAMACPP_DEFAULT_CTX
            );
        }

        #[test]
        fn zero_n_ctx_treated_as_absent() {
            let model = model_with_meta(0);
            assert_eq!(
                llamacpp_extract_ctx_from_model(&model, &ServerMode::Single, 0),
                LLAMACPP_DEFAULT_CTX
            );
        }
    }

    mod llamacpp_extract_ctx_arg {
        use super::super::*;

        #[test]
        fn extracts_value_after_flag() {
            let args = vec!["--ctx-size".into(), "4096".into()];
            assert_eq!(llamacpp_extract_ctx_arg(&args, "--ctx-size"), Some(4096));
        }

        #[test]
        fn returns_none_for_missing_flag() {
            let args = vec!["--model".into(), "foo.gguf".into()];
            assert_eq!(llamacpp_extract_ctx_arg(&args, "--ctx-size"), None);
        }

        #[test]
        fn returns_none_for_flag_at_end() {
            let args = vec!["--ctx-size".into()];
            assert_eq!(llamacpp_extract_ctx_arg(&args, "--ctx-size"), None);
        }

        #[test]
        fn returns_none_for_non_numeric_value() {
            let args = vec!["--ctx-size".into(), "abc".into()];
            assert_eq!(llamacpp_extract_ctx_arg(&args, "--ctx-size"), None);
        }

        #[test]
        fn finds_flag_among_others() {
            let args = vec![
                "--model".into(),
                "foo.gguf".into(),
                "--ctx-size".into(),
                "16384".into(),
                "--threads".into(),
                "8".into(),
            ];
            assert_eq!(llamacpp_extract_ctx_arg(&args, "--ctx-size"), Some(16384));
        }
    }

    mod llamacpp_props_vision {
        use super::super::*;

        #[test]
        fn reads_vision_from_modalities() {
            let props = json!({"modalities": {"vision": true, "audio": false}});
            assert_eq!(
                llamacpp_props_vision(&props, &ServerMode::Single),
                Some(true)
            );
        }

        #[test]
        fn returns_false_when_vision_disabled() {
            let props = json!({"modalities": {"vision": false, "audio": false}});
            assert_eq!(
                llamacpp_props_vision(&props, &ServerMode::Single),
                Some(false)
            );
        }

        #[test]
        fn returns_none_without_modalities() {
            let props = json!({"total_slots": 4});
            assert_eq!(llamacpp_props_vision(&props, &ServerMode::Single), None);
        }

        #[test]
        fn ignores_props_in_router_mode() {
            let props = json!({"role": "router", "modalities": {"vision": true}});
            assert_eq!(llamacpp_props_vision(&props, &ServerMode::Router), None);
        }
    }

    mod ollama_extract_context_length {
        use super::super::*;

        fn make_model_info(pairs: &[(&str, u64)]) -> serde_json::Map<String, Value> {
            let mut map = serde_json::Map::new();
            for (k, v) in pairs {
                map.insert(k.to_string(), Value::Number(serde_json::Number::from(*v)));
            }
            map
        }

        #[test]
        fn extracts_llama_context_length() {
            let info = make_model_info(&[("llama.context_length", 8192)]);
            assert_eq!(ollama_extract_context_length(&info), Some(8192));
        }

        #[test]
        fn extracts_gemma_context_length() {
            let info = make_model_info(&[("gemma3.context_length", 131072)]);
            assert_eq!(ollama_extract_context_length(&info), Some(131072));
        }

        #[test]
        fn extracts_plain_context_length() {
            let info = make_model_info(&[("context_length", 4096)]);
            assert_eq!(ollama_extract_context_length(&info), Some(4096));
        }

        #[test]
        fn prefers_architecture_specific_over_plain() {
            let info = make_model_info(&[("llama.context_length", 8192), ("context_length", 4096)]);
            assert_eq!(ollama_extract_context_length(&info), Some(8192));
        }

        #[test]
        fn returns_none_when_missing() {
            let info = make_model_info(&[("llama.embedding_length", 4096)]);
            assert_eq!(ollama_extract_context_length(&info), None);
        }

        #[test]
        fn returns_none_for_empty_map() {
            let info = serde_json::Map::new();
            assert_eq!(ollama_extract_context_length(&info), None);
        }

        #[test]
        fn ignores_non_numeric_value() {
            let mut map = serde_json::Map::new();
            map.insert(
                "llama.context_length".to_string(),
                Value::String("8192".into()),
            );
            assert_eq!(ollama_extract_context_length(&map), None);
        }
    }

    mod ollama_extract_num_ctx {
        use super::super::*;

        #[test]
        fn extracts_num_ctx_from_params() {
            let params = "temperature 0.7\nnum_ctx 4096\nseed 0";
            assert_eq!(ollama_extract_num_ctx(params), Some(4096));
        }

        #[test]
        fn handles_leading_whitespace() {
            let params = "  num_ctx  8192  ";
            assert_eq!(ollama_extract_num_ctx(params), Some(8192));
        }

        #[test]
        fn ignores_zero_num_ctx() {
            let params = "num_ctx 0";
            assert_eq!(ollama_extract_num_ctx(params), None);
        }

        #[test]
        fn returns_none_when_missing() {
            let params = "temperature 0.7\nseed 0";
            assert_eq!(ollama_extract_num_ctx(params), None);
        }

        #[test]
        fn returns_none_for_empty_string() {
            assert_eq!(ollama_extract_num_ctx(""), None);
        }

        #[test]
        fn returns_none_for_non_numeric_value() {
            let params = "num_ctx abc";
            assert_eq!(ollama_extract_num_ctx(params), None);
        }

        #[test]
        fn finds_num_ctx_among_other_params() {
            let params = "\
                temperature 0.8
                top_k 40
                top_p 0.9
                num_ctx 131072
                seed 1234
                ";
            assert_eq!(ollama_extract_num_ctx(params), Some(131072));
        }
    }
}
