//! OpenRouter's `POST /images`: one normalized request for every image model
//! it routes to, and the exact charge in `usage.cost`.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

use super::http::{BAD_GATEWAY, count, fetch, image, post_json, text};
use super::{GeneratedImage, ImageEndpoint, ImageRequest, ImageUsage};
use crate::AgentError;
use crate::types::ImageSource;

const IMAGES_PATH: &str = "/images";
const NO_IMAGE: &str = "OpenRouter returned no image";

pub(super) async fn generate(
    endpoint: &ImageEndpoint,
    request: &ImageRequest<'_>,
    accepted: &AtomicBool,
) -> Result<GeneratedImage, AgentError> {
    let url = format!("{}{IMAGES_PATH}", endpoint.base_url);
    let reply = post_json(endpoint, &url, &build_body(request)).await?;
    accepted.store(true, Ordering::Release);
    let source = reply
        .body
        .get("data")
        .and_then(|data| data.get(0))
        .and_then(|first| text(first, "b64_json"))
        .ok_or_else(|| AgentError::api(BAD_GATEWAY, NO_IMAGE))?;
    let bytes = fetch(source).await?;
    let usage = parse_usage(&reply.body).with_references(request.references);
    image(bytes, request.model, usage, Vec::new())
}

fn build_body(request: &ImageRequest<'_>) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("prompt".into(), json!(request.prompt));
    body.insert("n".into(), json!(1));
    if let Some((width, height)) = request.size.exact() {
        body.insert("size".into(), json!(format!("{width}x{height}")));
    } else {
        if let Some((width, height)) = request.size.aspect() {
            body.insert("aspect_ratio".into(), json!(format!("{width}:{height}")));
        }
        if let Some(tier) = request.size.tier() {
            body.insert("resolution".into(), json!(tier.label()));
        }
    }
    if let Some(quality) = request.quality {
        body.insert("quality".into(), json!(quality));
    }
    if let Some(seed) = request.seed {
        body.insert("seed".into(), json!(seed));
    }
    if !request.references.is_empty() {
        let references: Vec<Value> = request
            .references
            .iter()
            .filter_map(ImageSource::to_data_url)
            .map(|url| json!({"type": "image_url", "image_url": {"url": url}}))
            .collect();
        body.insert("input_references".into(), Value::Array(references));
    }
    Value::Object(body)
}

fn parse_usage(body: &Value) -> ImageUsage {
    let usage = body.get("usage").unwrap_or(&Value::Null);
    ImageUsage {
        text_input_tokens: count(usage, "prompt_tokens"),
        output_tokens: count(usage, "completion_tokens"),
        reported_cost: usage.get("cost").and_then(Value::as_f64),
        ..ImageUsage::default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{build_body, parse_usage};
    use crate::images::{ImageRequest, ImageSize};

    fn body(size: ImageSize) -> serde_json::Value {
        build_body(&ImageRequest {
            prompt: "a fox",
            model: "google/gemini-nano-banana-2.1",
            quality: None,
            size,
            references: &[],
            seed: Some(3),
        })
    }

    #[test]
    fn a_ratio_and_tier_are_sent_normalized() {
        let body = body(ImageSize::parse(Some("4K"), Some("16:9")).unwrap());
        assert_eq!(body["aspect_ratio"], "16:9");
        assert_eq!(body["resolution"], "4K");
        assert!(body.get("size").is_none());
        assert_eq!(body["seed"], 3);
    }

    #[test]
    fn exact_pixels_go_as_size_alone() {
        let body = body(ImageSize::pixels(1024, 1536));
        assert_eq!(body["size"], "1024x1536");
        assert!(body.get("aspect_ratio").is_none());
        assert!(body.get("resolution").is_none());
    }

    #[test]
    fn the_reported_cost_is_kept() {
        let usage = parse_usage(&json!({"usage": {"completion_tokens": 4175, "cost": 0.04}}));
        assert_eq!(usage.reported_cost, Some(0.04));
        assert_eq!(usage.output_tokens, 4175);
    }
}
