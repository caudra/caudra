//! OpenAI's `/images/generations` and `/images/edits`, and the servers that
//! copy them. What differs between them lives in [`Quirks`], keyed by the
//! backend's name; a custom endpoint gets the plainest dialect.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

use super::http::{BAD_GATEWAY, count, fetch, image, post_json, text};
use super::{GeneratedImage, ImageEndpoint, ImageRequest, ImageUsage};
use crate::AgentError;
use crate::types::ImageSource;

/// GPT image models take any size whose edges are multiples of this.
pub(super) const GPT_IMAGE_MULTIPLE: u32 = 16;
const GENERATIONS_PATH: &str = "/images/generations";
const EDITS_PATH: &str = "/images/edits";
const B64_JSON: &str = "b64_json";
const USD_TICKS_PER_DOLLAR: f64 = 1e10;
const NO_IMAGE: &str = "the image backend returned no image";
const IGNORES_QUALITY: &str = "this backend ignores quality";
const IGNORES_SEED: &str = "this backend ignores seed";
const OPENAI_BACKEND: &str = "openai";
const XAI_BACKEND: &str = "xai";

/// How a backend reads the size it is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeStyle {
    /// `size: "WxH"`, edges rounded to a multiple.
    Pixels { multiple: u32 },
    /// `aspect_ratio: "W:H"` and `resolution: "1k"`.
    AspectAndResolution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Quirks {
    size: SizeStyle,
    /// The `response_format` to ask for, when the server would otherwise
    /// answer with a URL.
    response_format: Option<&'static str>,
    quality: bool,
    seed: bool,
}

const PLAIN: Quirks = Quirks {
    size: SizeStyle::Pixels { multiple: 64 },
    response_format: Some(B64_JSON),
    quality: false,
    seed: true,
};

fn quirks(backend: &str) -> Quirks {
    match backend {
        OPENAI_BACKEND => Quirks {
            size: SizeStyle::Pixels {
                multiple: GPT_IMAGE_MULTIPLE,
            },
            response_format: None,
            quality: true,
            seed: false,
        },
        XAI_BACKEND => Quirks {
            size: SizeStyle::AspectAndResolution,
            response_format: Some(B64_JSON),
            quality: true,
            seed: false,
        },
        _ => PLAIN,
    }
}

pub(super) async fn generate(
    endpoint: &ImageEndpoint,
    request: &ImageRequest<'_>,
    accepted: &AtomicBool,
) -> Result<GeneratedImage, AgentError> {
    let quirks = quirks(&endpoint.backend);
    let (body, warnings) = build_body(request, quirks);
    let path = if request.references.is_empty() {
        GENERATIONS_PATH
    } else {
        EDITS_PATH
    };
    let reply = post_json(endpoint, &format!("{}{path}", endpoint.base_url), &body).await?;
    accepted.store(true, Ordering::Release);
    let first = reply
        .body
        .get("data")
        .and_then(|data| data.get(0))
        .ok_or_else(|| AgentError::api(BAD_GATEWAY, NO_IMAGE))?;
    let source = text(first, B64_JSON)
        .or_else(|| text(first, "url"))
        .ok_or_else(|| AgentError::api(BAD_GATEWAY, NO_IMAGE))?;
    let bytes = fetch(source).await?;
    let usage = parse_usage(&reply.body)
        .unwrap_or_default()
        .with_references(request.references);
    let model = text(&reply.body, "model").unwrap_or(request.model);
    image(bytes, model, usage, warnings)
}

fn build_body(request: &ImageRequest<'_>, quirks: Quirks) -> (Value, Vec<String>) {
    let mut body = Map::new();
    let mut warnings = Vec::new();
    body.insert("model".into(), json!(request.model));
    body.insert("prompt".into(), json!(request.prompt));
    body.insert("n".into(), json!(1));
    if let Some(format) = quirks.response_format {
        body.insert("response_format".into(), json!(format));
    }
    match quirks.size {
        SizeStyle::Pixels { multiple } => {
            if let Some((width, height)) = request.size.dimensions(multiple) {
                body.insert("size".into(), json!(format!("{width}x{height}")));
            }
        }
        SizeStyle::AspectAndResolution => {
            if let Some((width, height)) = request.size.aspect() {
                body.insert("aspect_ratio".into(), json!(format!("{width}:{height}")));
            }
            if let Some(tier) = request.size.tier() {
                body.insert(
                    "resolution".into(),
                    json!(tier.label().to_ascii_lowercase()),
                );
            }
        }
    }
    match (request.quality, quirks.quality) {
        (Some(quality), true) => {
            body.insert("quality".into(), json!(quality));
        }
        (Some(_), false) => warnings.push(IGNORES_QUALITY.to_owned()),
        (None, _) => {}
    }
    match (request.seed, quirks.seed) {
        (Some(seed), true) => {
            body.insert("seed".into(), json!(seed));
        }
        (Some(_), false) => warnings.push(IGNORES_SEED.to_owned()),
        (None, _) => {}
    }
    if !request.references.is_empty() {
        let images: Vec<Value> = request
            .references
            .iter()
            .filter_map(ImageSource::to_data_url)
            .map(|url| json!({"image_url": url}))
            .collect();
        body.insert("images".into(), Value::Array(images));
    }
    (Value::Object(body), warnings)
}

/// OpenAI's token counts, or xAI's exact charge.
fn parse_usage(body: &Value) -> Option<ImageUsage> {
    let usage = body.get("usage")?;
    let details = usage.get("input_tokens_details").unwrap_or(&Value::Null);
    let reported_cost = usage
        .get("cost_in_usd_ticks")
        .and_then(Value::as_f64)
        .map(|ticks| ticks / USD_TICKS_PER_DOLLAR);
    Some(ImageUsage {
        text_input_tokens: count(details, "text_tokens"),
        image_input_tokens: count(details, "image_tokens"),
        output_tokens: count(usage, "output_tokens"),
        reported_cost,
        ..ImageUsage::default()
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        IGNORES_QUALITY, OPENAI_BACKEND, PLAIN, Quirks, XAI_BACKEND, build_body, parse_usage,
        quirks,
    };
    use crate::images::{ImageRequest, ImageSize};
    use crate::types::{ImageMediaType, ImageSource};

    const MODEL: &str = "gpt-image-2.5-flare";
    const PIXEL: &str = "iVBORw0KGgo=";

    fn body(
        quirks: Quirks,
        size: ImageSize,
        references: &[ImageSource],
        seed: Option<u64>,
    ) -> (Value, Vec<String>) {
        build_body(
            &ImageRequest {
                prompt: "a fox",
                model: MODEL,
                quality: Some("high"),
                size,
                references,
                seed,
            },
            quirks,
        )
    }

    #[test]
    fn openai_takes_pixels_and_quality_and_returns_base64_unasked() {
        let (body, warnings) = body(
            quirks(OPENAI_BACKEND),
            ImageSize::parse(Some("2K"), Some("16:9")).unwrap(),
            &[],
            None,
        );
        assert_eq!(body["size"], "2048x1152");
        assert_eq!(body["quality"], "high");
        assert!(body.get("response_format").is_none());
        assert!(warnings.is_empty());
    }

    #[test]
    fn xai_takes_a_ratio_and_a_resolution() {
        let (body, _) = body(
            quirks(XAI_BACKEND),
            ImageSize::parse(Some("2K"), Some("3:2")).unwrap(),
            &[],
            None,
        );
        assert_eq!(body["aspect_ratio"], "3:2");
        assert_eq!(body["resolution"], "2k");
        assert!(body.get("size").is_none());
        assert_eq!(body["response_format"], "b64_json");
    }

    #[test]
    fn a_plain_server_drops_quality_with_a_warning_and_keeps_the_seed() {
        let (body, warnings) = body(PLAIN, ImageSize::default(), &[], Some(7));
        assert!(body.get("quality").is_none());
        assert_eq!(body["seed"], 7);
        assert_eq!(warnings, [IGNORES_QUALITY]);
    }

    #[test]
    fn references_go_as_data_urls() {
        let references = [ImageSource::new(ImageMediaType::Png, Arc::from(PIXEL))];
        let (body, _) = body(
            quirks(OPENAI_BACKEND),
            ImageSize::default(),
            &references,
            None,
        );
        assert_eq!(
            body["images"],
            json!([{"image_url": format!("data:image/png;base64,{PIXEL}")}])
        );
    }

    #[test_case(json!({"usage": {"input_tokens_details": {"text_tokens": 10, "image_tokens": 20}, "output_tokens": 4160}}), 10, 20, 4160, None; "openai_tokens")]
    #[test_case(json!({"usage": {"cost_in_usd_ticks": 400_000_000}}), 0, 0, 0, Some(0.04); "xai_ticks")]
    fn usage_is_read_from_either_dialect(
        reply: Value,
        text: u32,
        image: u32,
        output: u32,
        cost: Option<f64>,
    ) {
        let usage = parse_usage(&reply).unwrap();
        assert_eq!(
            (
                usage.text_input_tokens,
                usage.image_input_tokens,
                usage.output_tokens
            ),
            (text, image, output)
        );
        assert_eq!(usage.reported_cost, cost);
    }
}
