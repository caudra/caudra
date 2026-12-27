//! Image generation over the ChatGPT subscription (Codex) backend.
//!
//! This is not a public OpenAI API. It attaches the hosted `image_generation`
//! tool to a single-turn Responses request on the same endpoint the coding plan
//! already uses for chat, so generations bill against the user's ChatGPT plan
//! rather than API credits. The endpoint is undocumented and may change or be
//! restricted without notice.
//!
//! Deliberately separate from the chat `responses.rs`: that module converts
//! agent conversations and only ever emits `{"type": "function"}` tools. This
//! request carries no history and forces a hosted tool, so it owns its body.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use caudra_config::limits::EffectiveLimits;
use caudra_config::user_agent;
use futures_lite::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use http::Request;
use serde_json::{Value, json};
use tracing::debug;

use super::http::{BAD_GATEWAY, count, decode_base64, ignored, image};
use super::openai::GPT_IMAGE_MULTIPLE;
use super::{GeneratedImage, ImageEndpoint, ImageRequest, ImageUsage};
use crate::AgentError;
use crate::manifest::ManifestRegistry;
use crate::model::{Model, ModelPurpose, TokenUsage};
use crate::provider_accounts::{no_account, oauth_provider_account};
use crate::providers::oauth::{ProviderAccountStore, RefreshReason};
use crate::providers::openai::auth::{PROVIDER, build_coding_plan_resolved, refresh_tokens};
use crate::providers::openai::responses::parse_usage;
use crate::providers::{
    SseErrorDetail, SseErrorPayload, Timeouts, http_client, next_sse_line, proxy_route,
};
use crate::types::ImageSource;

const RESPONSES_PATH: &str = "/responses";
/// The subscription backend has no image endpoint of its own: a chat model of
/// this purpose runs the turn, and the hosted tool names the image model.
const MAINLINE_PURPOSE: ModelPurpose = ModelPurpose::Best;
const OUTPUT_FORMAT: &str = "png";
const OUTPUT_ITEM_DONE: &str = "response.output_item.done";
const RESPONSE_COMPLETED: &str = "response.completed";
const IMAGE_CALL_ITEM: &str = "image_generation_call";
const DONE_SENTINEL: &str = "[DONE]";
const INSTRUCTIONS: &str = "You are an image generation assistant. Always satisfy the request by \
     invoking the image_generation tool exactly once. Do not respond with text only.";
const NOT_AUTHENTICATED: &str = "the ChatGPT image backend needs a ChatGPT subscription; \
     run `caudra auth login openai` and choose the subscription option";
const NOT_SUBSCRIPTION: &str = "only the OpenAI subscription can generate images through ChatGPT";
const NO_MAINLINE: &str = "the model file names no OpenAI model to drive ChatGPT image generation";
const NO_RESULT: &str = "the ChatGPT backend returned no image; the prompt may have been refused";
const IGNORES_SEED: &str = "the ChatGPT backend ignores seed";

/// The headers and provider account name a subscription call signs with, refreshing
/// rather than handing back an expired token: a one-shot request has no
/// retry loop behind it. A hub provider account's token comes from its hub, which
/// alone refreshes it. Blocking.
pub(super) fn subscription_auth(
    provider: &str,
    limits: &EffectiveLimits,
) -> Result<(Vec<(String, String)>, String), AgentError> {
    if provider != PROVIDER {
        return Err(AgentError::Config {
            message: NOT_SUBSCRIPTION.into(),
        });
    }
    let missing = || AgentError::Config {
        message: NOT_AUTHENTICATED.into(),
    };
    let provider_account = oauth_provider_account(PROVIDER, Some(limits))
        .ok_or_else(|| no_account(limits, oauth_provider_account(PROVIDER, None), missing()))?;
    let name = provider_account.id.name.to_string();
    let tokens = ProviderAccountStore::for_provider_account(&provider_account)?
        .ok_or_else(missing)?
        .refresh(RefreshReason::Proactive, refresh_tokens)?;
    Ok((build_coding_plan_resolved(&tokens).headers, name))
}

fn mainline_model() -> Result<&'static str, AgentError> {
    ManifestRegistry::find_default_for_purpose(PROVIDER, MAINLINE_PURPOSE)
        .and_then(|entry| entry.prefixes.first().copied())
        .ok_or_else(|| AgentError::Config {
            message: NO_MAINLINE.into(),
        })
}

/// The list price of `usage` on the chat model that runs the requests.
pub fn chat_cost(usage: &TokenUsage) -> Option<f64> {
    Model::curated_default(PROVIDER, MAINLINE_PURPOSE)?.billed_cost(usage, false)
}

pub(super) async fn generate(
    endpoint: &ImageEndpoint,
    request: &ImageRequest<'_>,
    accepted: &AtomicBool,
) -> Result<GeneratedImage, AgentError> {
    let timeouts = Timeouts::default();
    let url = format!("{}{RESPONSES_PATH}", endpoint.base_url);
    let client = http_client(timeouts, &proxy_route(Some(&url)));
    let mainline = mainline_model()?;
    let body = serde_json::to_vec(&build_body(request, mainline))?;
    let http_request = endpoint
        .headers
        .iter()
        .fold(
            Request::builder()
                .method("POST")
                .uri(&url)
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .header("originator", "caudra")
                .header("user-agent", user_agent()),
            |builder, (name, value)| builder.header(name.as_str(), value.as_str()),
        )
        .body(body)?;

    debug!(
        mainline,
        image_model = request.model,
        references = request.references.len(),
        quality = request.quality.unwrap_or("auto"),
        size = %request.size,
        "requesting image generation"
    );

    let response = client.send(http_request).await?;
    if !response.status().is_success() {
        return Err(AgentError::from_response(response).await);
    }
    accepted.store(true, Ordering::Release);
    let streamed = parse_sse(BufReader::new(response.into_body()), timeouts.stream).await?;
    let usage = streamed.usage.with_references(request.references);
    let warnings = ignored(request.seed.is_some(), IGNORES_SEED);
    image(streamed.bytes, request.model, usage, warnings)
}

fn build_body(request: &ImageRequest<'_>, mainline: &str) -> Value {
    let mut content = vec![json!({"type": "input_text", "text": request.prompt})];
    content.extend(
        request
            .references
            .iter()
            .filter_map(ImageSource::to_data_url)
            .map(|url| json!({"type": "input_image", "image_url": url})),
    );

    let mut tool = json!({
        "type": "image_generation",
        "model": request.model,
        "output_format": OUTPUT_FORMAT,
    });
    if let Some(quality) = request.quality {
        tool["quality"] = json!(quality);
    }
    if let Some((width, height)) = request.size.dimensions(GPT_IMAGE_MULTIPLE) {
        tool["size"] = json!(format!("{width}x{height}"));
    }

    json!({
        "model": mainline,
        "instructions": INSTRUCTIONS,
        "input": [{"role": "user", "content": content}],
        "tools": [tool],
        "tool_choice": {"type": "image_generation"},
        "stream": true,
        "store": false,
    })
}

#[derive(Debug, Default)]
struct Streamed {
    bytes: Vec<u8>,
    usage: ImageUsage,
}

/// Reads to the end of the stream, so the `response.completed` usage that
/// follows the image is not lost.
async fn parse_sse(
    reader: impl AsyncBufRead + Unpin,
    stream_timeout: Duration,
) -> Result<Streamed, AgentError> {
    let mut lines = reader.lines();
    let mut deadline = Instant::now() + stream_timeout;
    let mut result: Option<Vec<u8>> = None;
    let mut usage = ImageUsage::default();

    while let Some(line) = next_sse_line(&mut lines, &mut deadline, stream_timeout).await? {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data.is_empty() || data == DONE_SENTINEL {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(error) = sse_error(&event) {
            return Err(error);
        }
        if result.is_none()
            && let Some(encoded) = image_result(&event)
        {
            result = Some(decode_base64(encoded)?);
        }
        if let Some(reported) = completed_usage(&event) {
            usage = reported;
        }
    }

    result
        .map(|bytes| Streamed { bytes, usage })
        .ok_or_else(|| AgentError::api(BAD_GATEWAY, NO_RESULT))
}

fn image_result(event: &Value) -> Option<&str> {
    if event.get("type")?.as_str()? != OUTPUT_ITEM_DONE {
        return None;
    }
    let item = event.get("item")?;
    if item.get("type")?.as_str()? != IMAGE_CALL_ITEM {
        return None;
    }
    item.get("result")?.as_str().filter(|r| !r.is_empty())
}

/// The image tool's own tokens, which `response.completed` reports apart
/// from the chat model's.
fn completed_usage(event: &Value) -> Option<ImageUsage> {
    if event.get("type")?.as_str()? != RESPONSE_COMPLETED {
        return None;
    }
    let response = event.get("response")?;
    let image_gen = &response["tool_usage"]["image_gen"];
    let details = &image_gen["input_tokens_details"];
    Some(ImageUsage {
        text_input_tokens: count(details, "text_tokens"),
        image_input_tokens: count(details, "image_tokens"),
        output_tokens: count(image_gen, "output_tokens"),
        chat: parse_usage(&response["usage"]),
        ..ImageUsage::default()
    })
}

/// Failures arrive either as a bare `error` event or nested under a
/// `response.failed` payload.
fn sse_error(event: &Value) -> Option<AgentError> {
    let error = event
        .get("error")
        .or_else(|| event.get("response")?.get("error"))
        .filter(|error| !error.is_null())?;
    let detail: SseErrorDetail = serde_json::from_value(error.clone()).ok()?;
    Some(SseErrorPayload { error: detail }.into_agent_error())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use futures_lite::io::Cursor;
    use test_case::test_case;

    use caudra_storage::auth::OAuthTokens;
    use caudra_storage::provider_accounts::{ProviderAccountName, StoredProviderAccountHealth};

    use super::*;
    use crate::images::ImageSize;
    use crate::provider_accounts::hub::{
        HubAssignment, HubLeases, HubProviderAccountKind, Lease, install_hub_leases,
    };
    use crate::types::ImageMediaType;

    const PIXEL: &str = "iVBORw0KGgo=";
    const HUB: &str = "hub-fingerprint";
    const HUB_PROVIDER_ACCOUNT: &str = "work";
    const LENT_ACCESS: &str = "lent-access-canary";
    const POOL_NAME: &str = "work-hub";

    /// A hub that lends this node its ChatGPT subscription `work`.
    struct Lending;

    impl HubLeases for Lending {
        fn assigned(&self) -> Vec<HubAssignment> {
            vec![HubAssignment {
                hub: HUB.to_owned(),
                provider: PROVIDER.to_owned(),
                provider_account: ProviderAccountName::new(HUB_PROVIDER_ACCOUNT).unwrap(),
                kind: HubProviderAccountKind::Subscription,
            }]
        }

        fn held(&self, _: &str, _: &str, _: &ProviderAccountName) -> Option<Lease> {
            Some(Lease::Access(OAuthTokens {
                access: LENT_ACCESS.to_owned(),
                refresh: String::new(),
                expires: u64::MAX,
                refresh_expires: None,
                account_id: None,
            }))
        }

        fn lease(
            &self,
            hub: &str,
            provider: &str,
            provider_account: &ProviderAccountName,
            _: Option<&str>,
        ) -> Result<Lease, AgentError> {
            Ok(self.held(hub, provider, provider_account).unwrap())
        }

        fn report_quota(
            &self,
            _: &str,
            _: &str,
            _: &ProviderAccountName,
            _: &StoredProviderAccountHealth,
        ) {
        }
    }

    /// Image generation over a hub's subscription signs with what the hub
    /// lent, never a local store that holds no such provider account.
    #[test]
    fn a_hub_subscription_signs_with_its_lease() {
        install_hub_leases(Arc::new(Lending));

        let (headers, provider_account) =
            subscription_auth(PROVIDER, &EffectiveLimits::default()).unwrap();

        assert_eq!(provider_account, POOL_NAME);
        assert!(
            headers.iter().any(|(_, value)| value.contains(LENT_ACCESS)),
            "{headers:?}"
        );
    }

    const STREAM_TIMEOUT: Duration = Duration::from_secs(5);
    const PROMPT: &str = "a red square";
    const IMAGE_MODEL: &str = "gpt-image-2.5-sunburst";
    const MAINLINE: &str = "chat-model";
    const MODERATION_MESSAGE: &str = "request rejected by safety system";

    fn request<'a>(references: &'a [ImageSource], size: ImageSize) -> ImageRequest<'a> {
        ImageRequest {
            prompt: PROMPT,
            model: IMAGE_MODEL,
            quality: Some("high"),
            size,
            references,
            seed: None,
        }
    }

    fn reference() -> ImageSource {
        ImageSource::new(ImageMediaType::Png, Arc::from(PIXEL))
    }

    fn run(sse: &str) -> Result<Streamed, AgentError> {
        smol::block_on(parse_sse(
            BufReader::new(Cursor::new(sse.to_owned().into_bytes())),
            STREAM_TIMEOUT,
        ))
    }

    fn image_event(result: &str) -> Value {
        json!({"type": OUTPUT_ITEM_DONE, "item": {"type": IMAGE_CALL_ITEM, "result": result}})
    }

    #[test]
    fn the_image_and_the_usage_after_it_are_both_read() {
        let completed = json!({
            "type": RESPONSE_COMPLETED,
            "response": {
                "usage": {"input_tokens": 400, "output_tokens": 70},
                "tool_usage": {"image_gen": {
                    "input_tokens": 50,
                    "input_tokens_details": {"text_tokens": 20, "image_tokens": 30},
                    "output_tokens": 1056,
                }},
            },
        });
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: {completed}\n\ndata: [DONE]\n\n",
            json!({"type": "response.created"}),
            image_event(PIXEL),
        );

        let streamed = run(&sse).unwrap();
        assert_eq!(streamed.bytes, BASE64.decode(PIXEL).unwrap());
        assert_eq!(streamed.usage.text_input_tokens, 20);
        assert_eq!(streamed.usage.image_input_tokens, 30);
        assert_eq!(streamed.usage.output_tokens, 1056);
        assert_eq!(streamed.usage.chat.context_tokens(), 470);
    }

    #[test_case(json!({"type": OUTPUT_ITEM_DONE, "item": {"type": "message", "result": PIXEL}}); "not_an_image_item")]
    #[test_case(image_event(""); "empty_result")]
    fn a_stream_without_an_image_reports_no_result(event: Value) {
        let error = run(&format!("data: {event}\n\ndata: [DONE]\n\n")).unwrap_err();
        assert!(error.to_string().contains(NO_RESULT), "{error}");
    }

    #[test]
    fn an_undecodable_result_is_the_backends_fault() {
        let error = run(&format!("data: {}\n\n", image_event("not!base64"))).unwrap_err();
        assert!(
            matches!(
                error,
                AgentError::Api {
                    status: BAD_GATEWAY,
                    ..
                }
            ),
            "{error}"
        );
    }

    #[test_case(json!({"type": "error", "error": {"type": "invalid_request_error", "message": MODERATION_MESSAGE}}) ; "bare_error_event")]
    #[test_case(json!({"type": "response.failed", "response": {"error": {"message": MODERATION_MESSAGE}}}) ; "nested_response_failed")]
    fn backend_errors_surface_before_the_stream_ends(event: Value) {
        let error = run(&format!("data: {event}\n\n")).unwrap_err();
        assert!(error.to_string().contains(MODERATION_MESSAGE), "{error}");
    }

    #[test]
    fn the_body_forces_the_hosted_tool_with_the_image_model_on_it() {
        let body = build_body(&request(&[], ImageSize::default()), MAINLINE);

        assert_eq!(body["model"], MAINLINE);
        assert_eq!(body["tool_choice"], json!({"type": "image_generation"}));
        assert_eq!(body["tools"][0]["type"], "image_generation");
        assert_eq!(body["tools"][0]["model"], IMAGE_MODEL);
        assert_eq!(body["tools"][0]["output_format"], OUTPUT_FORMAT);
        assert_eq!(body["tools"][0]["quality"], "high");
        assert!(body["tools"][0].get("size").is_none());
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
        assert_eq!(body["input"][0]["content"][0]["text"], PROMPT);
    }

    #[test]
    fn an_exact_size_is_sent_as_pixels() {
        let body = build_body(&request(&[], ImageSize::pixels(1024, 1536)), MAINLINE);
        assert_eq!(body["tools"][0]["size"], "1024x1536");
    }

    #[test]
    fn reference_images_follow_the_prompt_as_data_urls() {
        let references = [reference(), reference()];
        let body = build_body(&request(&references, ImageSize::default()), MAINLINE);
        let content = body["input"][0]["content"].as_array().unwrap();

        assert_eq!(content.len(), 3);
        for image in &content[1..] {
            assert_eq!(image["type"], "input_image");
            assert_eq!(image["image_url"], format!("data:image/png;base64,{PIXEL}"));
        }
    }

    #[test]
    fn the_mainline_model_comes_from_the_model_file() {
        assert!(!mainline_model().unwrap().is_empty());
    }
}
