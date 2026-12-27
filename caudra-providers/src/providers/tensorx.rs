use std::sync::{Arc, Mutex};

use flume::Sender;
use serde_json::{Value, json};

use crate::model::{Model, ModelInfo, ModelPricing};
use crate::provider::{BoxFuture, Provider, WireRequest};
use crate::provider_accounts::ResolvedProviderAccount;
use crate::{AgentError, CacheKey, Message, ProviderEvent, RequestOptions, StreamResponse};

use super::ResolvedAuth;
use super::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider, apply_output_controls};

static CONFIG: OpenAiCompatConfig = OpenAiCompatConfig {
    slug: "tensorx",
    base_url: "https://api.tensorx.ai/v1",
    max_tokens_field: "max_tokens",
    include_stream_usage: true,
    provider_name: "TensorX",
};

inventory::submit!(caudra_config::providers::BuiltInProvider {
    slug: "tensorx",
    display_name: "TensorX",
    protocol: caudra_config::providers::Protocol::Openai,
    default_base_url: "https://api.tensorx.ai/v1",
    default_api_key_env: "TENSORX_API_KEY",
    default_model: "tensorx/z-ai/glm-5.2",
    plans: None,
    login_url: Some("https://tensorx.ai"),
    needs_url: false,
});

#[derive(Debug)]
struct TensorXModelInfo {
    has_thinking: bool,
    has_reasoning_effort: bool,
}

pub struct TensorX {
    compat: OpenAiCompatProvider,
    auth: Arc<Mutex<ResolvedAuth>>,
    system_prefix: Option<String>,
}

impl TensorX {
    pub fn new(
        provider_account: &ResolvedProviderAccount,
        timeouts: super::Timeouts,
    ) -> Result<Self, AgentError> {
        Ok(Self {
            compat: OpenAiCompatProvider::new(&CONFIG, timeouts),
            auth: Arc::new(Mutex::new(ResolvedAuth::bearer(
                provider_account.api_key()?,
            ))),
            system_prefix: None,
        })
    }

    pub(crate) fn with_auth(auth: Arc<Mutex<ResolvedAuth>>, timeouts: super::Timeouts) -> Self {
        Self {
            compat: OpenAiCompatProvider::new(&CONFIG, timeouts),
            auth,
            system_prefix: None,
        }
    }

    pub(crate) fn with_system_prefix(mut self, prefix: Option<String>) -> Self {
        self.system_prefix = prefix;
        self
    }

    /// What a turn posts, for the send and the dry run alike.
    fn request(
        &self,
        auth: &ResolvedAuth,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
    ) -> WireRequest {
        let mut buf = String::new();
        let system = super::with_prefix(&self.system_prefix, system, &mut buf);
        let mut body = self.compat.build_body(model, messages, system, tools);

        let (has_thinking, has_reasoning_effort) =
            crate::model_registry::provider_info::<TensorXModelInfo>("tensorx", &model.id)
                .map_or((false, false), |info| {
                    (info.has_thinking, info.has_reasoning_effort)
                });

        if has_thinking {
            body["thinking"] = json!(opts.thinking.is_enabled());
        }
        if has_reasoning_effort {
            opts.thinking.apply_reasoning_effort(&mut body, model);
        }
        // Fallback for deepseek models that use chat_template_kwargs
        else if !has_thinking
            && opts.thinking.is_enabled()
            && model.id.starts_with("deepseek/deepseek-v4")
        {
            body["chat_template_kwargs"] = json!({"thinking": true});
        }

        apply_output_controls(&mut body, opts);
        WireRequest::post(self.compat.chat_url(auth), body)
    }
}

impl Provider for TensorX {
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
            let wire = self.request(&auth, model, messages, system, tools, &opts);
            self.compat
                .do_stream(model, &[], &wire, event_tx, &auth)
                .await
        })
    }

    /// Chat Completions has a field for every control.
    fn refuses(&self, _model: &Model, _opts: &RequestOptions) -> Option<String> {
        None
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
        Ok(self.request(&auth, model, messages, system, tools, opts))
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async move {
            let auth = self.auth.lock().unwrap().clone();
            let url = format!("{}/model/info", CONFIG.base_url);
            let text = self.compat.get_text(&auth, &url).await?;
            let body: Value = serde_json::from_str(&text)?;

            let mut models: Vec<ModelInfo> = body["data"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|entry| {
                            let id = entry["model_name"].as_str()?;
                            let info = entry.get("model_info")?;

                            // Only include models with mode "chat" or mode null
                            let mode_ok = info
                                .get("mode")
                                .and_then(|v| v.as_str())
                                .is_none_or(|m| m == "chat");
                            if !mode_ok {
                                return None;
                            }

                            // Context window: prefer max_tokens, fall back to max_input_tokens
                            let context_window = info["max_tokens"]
                                .as_u64()
                                .or_else(|| info["max_input_tokens"].as_u64())
                                .and_then(|v| u32::try_from(v).ok());

                            // FIXME: API rejects requests if we request the maximum number of
                            // output tokens. It checks input+max_output<=context_window
                            // let max_output_tokens = info["max_output_tokens"]
                            //     .as_u64()
                            //     .and_then(|v| u32::try_from(v).ok());
                            let max_output_tokens = None;

                            // Convert per-token costs to per-million costs
                            let input_cost = info["input_cost_per_token"].as_f64();
                            let output_cost = info["output_cost_per_token"].as_f64();
                            let pricing = if input_cost.is_some() || output_cost.is_some() {
                                let per_million = 1_000_000.0;
                                Some(ModelPricing {
                                    input: input_cost.unwrap_or(0.0) * per_million,
                                    output: output_cost.unwrap_or(0.0) * per_million,
                                    cache_write: info["cache_creation_input_token_cost"]
                                        .as_f64()
                                        .unwrap_or(0.0)
                                        * per_million,
                                    cache_read: info["cache_read_input_token_cost"]
                                        .as_f64()
                                        .unwrap_or(0.0)
                                        * per_million,
                                    fast: None,
                                    tiers: ModelPricing::UNTIERED,
                                })
                            } else {
                                None
                            };

                            let supports_vision = info
                                .get("supports_vision")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);

                            let supports_thinking =
                                info.get("supports_reasoning").and_then(Value::as_bool);

                            let supported_params = info
                                .get("supported_openai_params")
                                .and_then(Value::as_array)
                                .map(|params| TensorXModelInfo {
                                    has_thinking: params
                                        .iter()
                                        .any(|v| v.as_str() == Some("thinking")),
                                    has_reasoning_effort: params
                                        .iter()
                                        .any(|v| v.as_str() == Some("reasoning_effort")),
                                });

                            Some(ModelInfo {
                                id: id.to_string(),
                                context_window,
                                window_excludes_output: false,
                                max_output_tokens,
                                pricing,
                                supports_thinking,
                                supports_vision: Some(supports_vision),
                                reasoning_options: None,
                                provider_info: supported_params
                                    .map(|p| Arc::new(p) as Arc<dyn std::any::Any + Send + Sync>),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            models.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(models)
        })
    }
}
