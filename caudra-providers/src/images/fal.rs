//! fal's queue: submit to `queue.fal.run/{model}`, poll the `status_url` it
//! answers with, then fetch the `response_url`, whose
//! `X-Fal-Billable-Units` header says what the job was billed.

use std::sync::atomic::{AtomicBool, Ordering};

use isahc::http::HeaderMap;
use serde_json::{Map, Value, json};

use super::http::{BAD_GATEWAY, Backoff, fetch, get_json, ignored, image, post_json, text};
use super::{GeneratedImage, ImageEndpoint, ImageRequest, ImageUsage};
use crate::AgentError;
use crate::types::ImageSource;

const COMPLETED: &str = "COMPLETED";
const PENDING_STATES: [&str; 2] = ["IN_QUEUE", "IN_PROGRESS"];
const BILLABLE_UNITS: &str = "x-fal-billable-units";
const OUTPUT_FORMAT: &str = "png";
const NO_JOB: &str = "fal accepted no job";
const NO_IMAGE: &str = "fal returned no image";
const IGNORES_QUALITY: &str = "fal ignores quality";

pub(super) async fn generate(
    endpoint: &ImageEndpoint,
    request: &ImageRequest<'_>,
    accepted: &AtomicBool,
) -> Result<GeneratedImage, AgentError> {
    let url = format!("{}/{}", endpoint.base_url, request.model);
    let (body, warnings) = build_body(request);
    let submitted = post_json(endpoint, &url, &body).await?.body;
    let (Some(status_url), Some(response_url)) = (
        text(&submitted, "status_url"),
        text(&submitted, "response_url"),
    ) else {
        return Err(AgentError::api(BAD_GATEWAY, NO_JOB));
    };
    accepted.store(true, Ordering::Release);

    let mut backoff = Backoff::new();
    loop {
        backoff.wait().await?;
        if is_done(&get_json(endpoint, status_url).await?.body)? {
            break;
        }
    }
    let reply = get_json(endpoint, response_url).await?;
    let source = reply
        .body
        .get("images")
        .and_then(|images| images.get(0))
        .and_then(|first| text(first, "url"))
        .ok_or_else(|| AgentError::api(BAD_GATEWAY, NO_IMAGE))?;
    let bytes = fetch(source).await?;
    let usage = ImageUsage {
        billable_units: billable_units(&reply.headers),
        ..ImageUsage::default()
    }
    .with_references(request.references);
    image(bytes, request.model, usage, warnings)
}

fn build_body(request: &ImageRequest<'_>) -> (Value, Vec<String>) {
    let mut body = Map::new();
    body.insert("prompt".into(), json!(request.prompt));
    body.insert("num_images".into(), json!(1));
    body.insert("output_format".into(), json!(OUTPUT_FORMAT));
    if let Some((width, height)) = request.size.exact() {
        body.insert(
            "image_size".into(),
            json!({"width": width, "height": height}),
        );
    } else {
        if let Some((width, height)) = request.size.aspect() {
            body.insert("aspect_ratio".into(), json!(format!("{width}:{height}")));
        }
        if let Some(tier) = request.size.tier() {
            body.insert("resolution".into(), json!(tier.label()));
        }
    }
    if let Some(seed) = request.seed {
        body.insert("seed".into(), json!(seed));
    }
    if !request.references.is_empty() {
        let urls: Vec<String> = request
            .references
            .iter()
            .filter_map(ImageSource::to_data_url)
            .collect();
        body.insert("image_urls".into(), json!(urls));
    }
    (
        Value::Object(body),
        ignored(request.quality.is_some(), IGNORES_QUALITY),
    )
}

fn is_done(status: &Value) -> Result<bool, AgentError> {
    match text(status, "status") {
        Some(COMPLETED) => Ok(true),
        Some(state) if PENDING_STATES.contains(&state) => Ok(false),
        state => Err(AgentError::api(
            BAD_GATEWAY,
            format!(
                "fal failed the job: {}",
                text(status, "error").or(state).unwrap_or("no status")
            ),
        )),
    }
}

fn billable_units(headers: &HeaderMap) -> Option<f64> {
    headers
        .get(BILLABLE_UNITS)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|units: &f64| units.is_finite() && *units >= 0.0)
}

#[cfg(test)]
mod tests {
    use isahc::http::{HeaderMap, HeaderValue};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{BILLABLE_UNITS, billable_units, build_body, is_done};
    use crate::images::{ImageRequest, ImageSize};

    fn body(size: ImageSize) -> Value {
        build_body(&ImageRequest {
            prompt: "a fox",
            model: "fal-ai/flux-2/pro",
            quality: None,
            size,
            references: &[],
            seed: None,
        })
        .0
    }

    #[test]
    fn exact_pixels_go_as_an_image_size_object() {
        assert_eq!(
            body(ImageSize::pixels(1024, 768))["image_size"],
            json!({"width": 1024, "height": 768})
        );
    }

    #[test]
    fn a_ratio_and_tier_go_as_they_were_asked() {
        let body = body(ImageSize::parse(Some("2K"), Some("9:16")).unwrap());
        assert_eq!(body["aspect_ratio"], "9:16");
        assert_eq!(body["resolution"], "2K");
        assert!(body.get("image_size").is_none());
    }

    #[test_case(json!({"status": "IN_QUEUE"}), Some(false); "queued")]
    #[test_case(json!({"status": "IN_PROGRESS"}), Some(false); "running")]
    #[test_case(json!({"status": "COMPLETED"}), Some(true); "done")]
    #[test_case(json!({"status": "FAILED", "error": "boom"}), None; "failed")]
    fn statuses_map_to_progress_or_errors(status: Value, expected: Option<bool>) {
        assert_eq!(is_done(&status).ok(), expected);
    }

    #[test_case("1.5", Some(1.5); "fraction")]
    #[test_case("nan", None; "not_a_number")]
    #[test_case("-1", None; "negative")]
    fn billable_units_are_read_from_the_header(value: &str, expected: Option<f64>) {
        let mut headers = HeaderMap::new();
        headers.insert(BILLABLE_UNITS, HeaderValue::from_str(value).unwrap());
        assert_eq!(billable_units(&headers), expected);
    }
}
