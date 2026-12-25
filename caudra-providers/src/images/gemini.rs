//! Gemini image models through `generateContent`: the image comes back as an
//! inline part, and the tokens it used in `usageMetadata`.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

use super::http::{BAD_GATEWAY, count, decode_base64, ignored, image, post_json, text};
use super::{GeneratedImage, ImageEndpoint, ImageRequest, ImageUsage};
use crate::AgentError;
use crate::providers::urlenc;

const NO_IMAGE: &str = "Gemini returned no image";
const IMAGE_MODALITY: &str = "IMAGE";
const IGNORES_QUALITY: &str = "Gemini ignores quality";

pub(super) async fn generate(
    endpoint: &ImageEndpoint,
    request: &ImageRequest<'_>,
    accepted: &AtomicBool,
) -> Result<GeneratedImage, AgentError> {
    let url = format!(
        "{}/models/{}:generateContent",
        endpoint.base_url,
        urlenc(request.model)
    );
    let (body, warnings) = build_body(request);
    let reply = post_json(endpoint, &url, &body).await?;
    accepted.store(true, Ordering::Release);
    let data = inline_image(&reply.body).ok_or_else(|| no_image(&reply.body))?;
    let usage = parse_usage(&reply.body).with_references(request.references);
    let model = text(&reply.body, "modelVersion").unwrap_or(request.model);
    image(decode_base64(data)?, model, usage, warnings)
}

fn build_body(request: &ImageRequest<'_>) -> (Value, Vec<String>) {
    let mut parts = vec![json!({"text": request.prompt})];
    parts.extend(request.references.iter().filter_map(|reference| {
        Some(json!({"inline_data": {
            "mime_type": reference.media_type.mime(),
            "data": reference.data()?.as_ref(),
        }}))
    }));
    let mut image_config = Map::new();
    if let Some((width, height)) = request.size.aspect() {
        image_config.insert("aspectRatio".into(), json!(format!("{width}:{height}")));
    }
    if let Some(tier) = request.size.tier() {
        image_config.insert("imageSize".into(), json!(tier.label()));
    }
    let mut config = Map::new();
    config.insert("responseModalities".into(), json!(["TEXT", IMAGE_MODALITY]));
    config.insert("imageConfig".into(), Value::Object(image_config));
    if let Some(seed) = request.seed {
        config.insert("seed".into(), json!(seed));
    }
    let body = json!({
        "contents": [{"role": "user", "parts": parts}],
        "generationConfig": config,
    });
    (body, ignored(request.quality.is_some(), IGNORES_QUALITY))
}

fn inline_image(body: &Value) -> Option<&str> {
    body.get("candidates")?
        .as_array()?
        .iter()
        .filter_map(|candidate| candidate.get("content")?.get("parts")?.as_array())
        .flatten()
        .find_map(|part| {
            let inline = part.get("inlineData").or_else(|| part.get("inline_data"))?;
            text(inline, "data")
        })
}

/// Why no image came back: the block or finish reason when there is one,
/// and any text the model answered with instead.
fn no_image(body: &Value) -> AgentError {
    let candidate = body
        .get("candidates")
        .and_then(|candidates| candidates.get(0));
    let reason = body
        .get("promptFeedback")
        .and_then(|feedback| text(feedback, "blockReason"))
        .or_else(|| candidate.and_then(|candidate| text(candidate, "finishReason")));
    let said = candidate
        .and_then(|candidate| candidate.get("content")?.get("parts")?.as_array())
        .into_iter()
        .flatten()
        .filter_map(|part| text(part, "text"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut message = NO_IMAGE.to_owned();
    if let Some(reason) = reason {
        message.push_str(&format!(" ({reason})"));
    }
    if !said.is_empty() {
        message.push_str(&format!(": {said}"));
    }
    AgentError::api(BAD_GATEWAY, message)
}

fn parse_usage(body: &Value) -> ImageUsage {
    let metadata = body.get("usageMetadata").unwrap_or(&Value::Null);
    let (mut text_tokens, mut image_tokens) = (0, 0);
    for detail in metadata
        .get("promptTokensDetails")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let tokens = count(detail, "tokenCount");
        match detail.get("modality").and_then(Value::as_str) {
            Some(IMAGE_MODALITY) => image_tokens += tokens,
            _ => text_tokens += tokens,
        }
    }
    if text_tokens == 0 && image_tokens == 0 {
        text_tokens = count(metadata, "promptTokenCount");
    }
    ImageUsage {
        text_input_tokens: text_tokens,
        image_input_tokens: image_tokens,
        output_tokens: count(metadata, "candidatesTokenCount"),
        ..ImageUsage::default()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::{IGNORES_QUALITY, NO_IMAGE, build_body, inline_image, no_image, parse_usage};
    use crate::images::{ImageRequest, ImageSize};
    use crate::types::{ImageMediaType, ImageSource};

    const PIXEL: &str = "iVBORw0KGgo=";

    #[test]
    fn the_size_becomes_an_image_config_and_references_inline_parts() {
        let references = [ImageSource::new(ImageMediaType::Png, Arc::from(PIXEL))];
        let (body, warnings) = build_body(&ImageRequest {
            prompt: "a fox",
            model: "gemini-nano-banana-2.1",
            quality: Some("high"),
            size: ImageSize::parse(Some("2K"), Some("21:9")).unwrap(),
            references: &references,
            seed: Some(9),
        });
        let config = &body["generationConfig"];
        assert_eq!(config["imageConfig"]["aspectRatio"], "21:9");
        assert_eq!(config["imageConfig"]["imageSize"], "2K");
        assert_eq!(config["seed"], 9);
        let parts = body["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[1]["inline_data"]["data"], PIXEL);
        assert_eq!(warnings, [IGNORES_QUALITY]);
    }

    #[test]
    fn the_first_inline_part_is_the_image() {
        let reply = json!({"candidates": [{"content": {"parts": [
            {"text": "Here you go"},
            {"inlineData": {"mimeType": "image/png", "data": PIXEL}},
        ]}}]});
        assert_eq!(inline_image(&reply), Some(PIXEL));
    }

    #[test]
    fn a_refusal_names_its_reason_and_what_the_model_said() {
        let reply = json!({"candidates": [{"finishReason": "IMAGE_SAFETY", "content": {"parts": [{"text": "I can't draw that."}]}}]});
        let message = no_image(&reply).to_string();
        assert!(message.contains(NO_IMAGE), "{message}");
        assert!(message.contains("IMAGE_SAFETY"), "{message}");
        assert!(message.contains("I can't draw that."), "{message}");
    }

    #[test]
    fn prompt_tokens_split_by_modality() {
        let usage = parse_usage(&json!({"usageMetadata": {
            "promptTokenCount": 300,
            "candidatesTokenCount": 1290,
            "promptTokensDetails": [
                {"modality": "TEXT", "tokenCount": 42},
                {"modality": "IMAGE", "tokenCount": 258},
            ],
        }}));
        assert_eq!(usage.text_input_tokens, 42);
        assert_eq!(usage.image_input_tokens, 258);
        assert_eq!(usage.output_tokens, 1290);
    }
}
