//! Black Forest Labs: submit to `POST /{model}`, poll the `polling_url` it
//! answers with, then download the signed result before it expires.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

use super::http::{BAD_GATEWAY, Backoff, download, get_json, ignored, image, post_json, text};
use super::{GeneratedImage, ImageEndpoint, ImageRequest, ImageUsage};
use crate::AgentError;
use crate::providers::urlenc;

/// FLUX.2 takes edges in multiples of this.
const FLUX_MULTIPLE: u32 = 16;
const READY: &str = "Ready";
const PENDING_STATES: [&str; 2] = ["Pending", "Queued"];
const MODERATED: &str = "Moderated";
const OUTPUT_FORMAT: &str = "png";
const USD_PER_CREDIT: f64 = 0.01;
const NO_JOB: &str = "Black Forest Labs accepted no job";
const NO_RESULT: &str = "Black Forest Labs reported the job ready without an image";
const IGNORES_QUALITY: &str = "Black Forest Labs ignores quality";
/// The status a refusal maps to: the request was understood and declined.
const REFUSED: u16 = 400;

pub(super) async fn generate(
    endpoint: &ImageEndpoint,
    request: &ImageRequest<'_>,
    accepted: &AtomicBool,
) -> Result<GeneratedImage, AgentError> {
    let url = format!("{}/{}", endpoint.base_url, urlenc(request.model));
    let (body, warnings) = build_body(request);
    let submitted = post_json(endpoint, &url, &body).await?.body;
    let polling_url = text(&submitted, "polling_url")
        .ok_or_else(|| AgentError::api(BAD_GATEWAY, NO_JOB))?
        .to_owned();
    accepted.store(true, Ordering::Release);
    let reported_cost = submitted
        .get("cost")
        .and_then(Value::as_f64)
        .map(|credits| credits * USD_PER_CREDIT);

    let mut backoff = Backoff::new();
    let sample = loop {
        backoff.wait().await?;
        if let Some(sample) = poll_state(&get_json(endpoint, &polling_url).await?.body)? {
            break sample;
        }
    };
    let bytes = download(&sample).await?;
    let usage = ImageUsage {
        reported_cost,
        ..ImageUsage::default()
    }
    .with_references(request.references);
    image(bytes, request.model, usage, warnings)
}

fn build_body(request: &ImageRequest<'_>) -> (Value, Vec<String>) {
    let mut body = Map::new();
    body.insert("prompt".into(), json!(request.prompt));
    body.insert("output_format".into(), json!(OUTPUT_FORMAT));
    if let Some((width, height)) = request.size.dimensions(FLUX_MULTIPLE) {
        body.insert("width".into(), json!(width));
        body.insert("height".into(), json!(height));
    }
    if let Some(seed) = request.seed {
        body.insert("seed".into(), json!(seed));
    }
    for (index, reference) in request.references.iter().enumerate() {
        let Some(data) = reference.data() else {
            continue;
        };
        let key = match index {
            0 => "input_image".to_owned(),
            _ => format!("input_image_{}", index + 1),
        };
        body.insert(key, json!(data.as_ref()));
    }
    (
        Value::Object(body),
        ignored(request.quality.is_some(), IGNORES_QUALITY),
    )
}

/// The sample URL once the job is ready, `None` while it runs, and an
/// error for a refusal or a failure.
fn poll_state(status: &Value) -> Result<Option<String>, AgentError> {
    match text(status, "status") {
        Some(READY) => status
            .get("result")
            .and_then(|result| text(result, "sample"))
            .map(|sample| Some(sample.to_owned()))
            .ok_or_else(|| AgentError::api(BAD_GATEWAY, NO_RESULT)),
        Some(state) if PENDING_STATES.contains(&state) => Ok(None),
        Some(state) if state.contains(MODERATED) => Err(AgentError::api(
            REFUSED,
            format!("Black Forest Labs refused the request: {state}"),
        )),
        state => Err(AgentError::api(
            BAD_GATEWAY,
            format!(
                "Black Forest Labs failed the job: {}",
                state.unwrap_or("no status")
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{build_body, poll_state};
    use crate::AgentError;
    use crate::images::{ImageRequest, ImageSize};
    use crate::types::{ImageMediaType, ImageSource};

    const SAMPLE: &str = "https://delivery.bfl.ai/sample.png";

    #[test]
    fn references_are_numbered_from_the_second() {
        let reference = ImageSource::new(ImageMediaType::Png, Arc::from("AAAA"));
        let references = [reference.clone(), reference.clone(), reference];
        let (body, _) = build_body(&ImageRequest {
            prompt: "a fox",
            model: "flux-2-pro",
            quality: None,
            size: ImageSize::parse(Some("1K"), Some("16:9")).unwrap(),
            references: &references,
            seed: Some(1),
        });
        assert_eq!(body["width"], 1024);
        assert_eq!(body["height"], 576);
        assert!(body.get("input_image").is_some());
        assert!(body.get("input_image_2").is_some());
        assert!(body.get("input_image_3").is_some());
        assert!(body.get("input_image_1").is_none());
    }

    #[test_case(json!({"status": "Pending"}), Ok(None); "pending")]
    #[test_case(json!({"status": "Ready", "result": {"sample": SAMPLE}}), Ok(Some(SAMPLE)); "ready")]
    #[test_case(json!({"status": "Content Moderated"}), Err(400); "moderated")]
    #[test_case(json!({"status": "Error"}), Err(502); "failed")]
    #[test_case(json!({"status": "Ready", "result": {}}), Err(502); "ready_without_sample")]
    fn poll_states_map_to_progress_or_errors(status: Value, expected: Result<Option<&str>, u16>) {
        let actual = poll_state(&status).map_err(|error| match error {
            AgentError::Api { status, .. } => status,
            other => panic!("unexpected {other}"),
        });
        assert_eq!(actual, expected.map(|sample| sample.map(str::to_owned)));
    }
}
