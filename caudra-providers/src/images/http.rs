//! The HTTP plumbing the adapters share: JSON in and out, downloads of
//! result URLs, and turning returned bytes into a [`GeneratedImage`].

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use caudra_config::user_agent;
use caudra_storage::media::dimensions;
use futures_lite::AsyncReadExt;
use isahc::http::HeaderMap;
use isahc::http::request::Builder;
use isahc::{AsyncBody, AsyncReadResponseExt, HttpClient, Request, Response};
use serde_json::Value;
use smol::Timer;
use tracing::debug;

use super::{GeneratedImage, ImageEndpoint, ImageUsage, sniff_media_type};
use crate::AgentError;
use crate::providers::{Timeouts, http_client, proxy_route};
use crate::types::ImageSource;

/// A download larger than this is not an image anyone asked for.
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// The backend answered, so a malformed answer is its fault, not the caller's.
pub(super) const BAD_GATEWAY: u16 = 502;
const DOWNLOAD_TIMEOUTS: Timeouts = Timeouts {
    connect: Duration::from_secs(10),
    stream: Duration::from_secs(60),
};
const FIRST_POLL: Duration = Duration::from_millis(500);
const LONGEST_POLL: Duration = Duration::from_secs(5);
const POLL_GROWTH: f64 = 1.5;
const POLL_DEADLINE: Duration = Duration::from_secs(10 * 60);
const NOT_AN_IMAGE: &str = "returned bytes that are not a PNG, JPEG, GIF or WebP image";
const TOO_LARGE: &str = "returned an image larger than 64 MiB";
const UNDECODABLE: &str = "returned undecodable base64";

/// A JSON answer and the headers it came with.
pub(super) struct Reply {
    pub body: Value,
    pub headers: HeaderMap,
}

fn client(url: &str) -> HttpClient {
    http_client(Timeouts::default(), &proxy_route(Some(url)))
}

fn signed(endpoint: &ImageEndpoint, method: &str, url: &str) -> Builder {
    endpoint.headers.iter().fold(
        Request::builder()
            .method(method)
            .uri(url)
            .header("accept", "application/json")
            .header("user-agent", user_agent()),
        |builder, (name, value)| builder.header(name.as_str(), value.as_str()),
    )
}

pub(super) async fn post_json(
    endpoint: &ImageEndpoint,
    url: &str,
    body: &Value,
) -> Result<Reply, AgentError> {
    debug!(backend = endpoint.backend, url, "sending image request");
    let request = signed(endpoint, "POST", url)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(body)?)?;
    reply(client(url).send_async(request).await?).await
}

pub(super) async fn get_json(endpoint: &ImageEndpoint, url: &str) -> Result<Reply, AgentError> {
    let request = signed(endpoint, "GET", url).body(())?;
    reply(client(url).send_async(request).await?).await
}

async fn reply(mut response: Response<AsyncBody>) -> Result<Reply, AgentError> {
    if !response.status().is_success() {
        return Err(AgentError::from_response(response).await);
    }
    let headers = response.headers().clone();
    let text = response.text().await?;
    let body = serde_json::from_str(&text)
        .map_err(|error| AgentError::api(BAD_GATEWAY, format!("unreadable reply: {error}")))?;
    Ok(Reply { body, headers })
}

/// Fetches a result URL. It carries no credential: the URLs backends hand
/// out are signed or public.
pub(super) async fn download(url: &str) -> Result<Vec<u8>, AgentError> {
    let request = Request::get(url)
        .header("user-agent", user_agent())
        .body(())?;
    let client = http_client(DOWNLOAD_TIMEOUTS, &proxy_route(Some(url)));
    let response = client.send_async(request).await?;
    if !response.status().is_success() {
        return Err(AgentError::from_response(response).await);
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(AgentError::api(BAD_GATEWAY, TOO_LARGE));
    }
    Ok(bytes)
}

pub(super) fn decode_base64(data: &str) -> Result<Vec<u8>, AgentError> {
    BASE64
        .decode(data.trim())
        .map_err(|error| AgentError::api(BAD_GATEWAY, format!("{UNDECODABLE}: {error}")))
}

/// The bytes of an image given as base64 or as a URL, data URLs included.
pub(super) async fn fetch(source: &str) -> Result<Vec<u8>, AgentError> {
    match source.strip_prefix("data:") {
        Some(data_url) => decode_base64(
            data_url
                .split_once(',')
                .map_or(data_url, |(_, payload)| payload),
        ),
        None if source.starts_with("https://") || source.starts_with("http://") => {
            download(source).await
        }
        None => decode_base64(source),
    }
}

/// Wraps returned bytes, filling in the media type and the output size.
pub(super) fn image(
    bytes: Vec<u8>,
    model: impl Into<String>,
    mut usage: ImageUsage,
    warnings: Vec<String>,
) -> Result<GeneratedImage, AgentError> {
    let media_type =
        sniff_media_type(&bytes).ok_or_else(|| AgentError::api(BAD_GATEWAY, NOT_AN_IMAGE))?;
    usage.images = usage.images.max(1);
    if usage.output_pixels == 0
        && let Some((width, height)) = dimensions(&bytes)
    {
        usage.output_pixels = u64::from(width) * u64::from(height);
    }
    Ok(GeneratedImage {
        bytes,
        media_type,
        model: model.into(),
        usage,
        warnings,
    })
}

impl ImageUsage {
    /// Adds the count and pixels of the reference images, for pricing.
    pub(super) fn with_references(self, references: &[ImageSource]) -> Self {
        let input_pixels = references
            .iter()
            .filter_map(|reference| {
                reference.dimensions().or_else(|| {
                    let bytes = BASE64.decode(reference.data()?.as_bytes()).ok()?;
                    dimensions(&bytes)
                })
            })
            .map(|(width, height)| u64::from(width) * u64::from(height))
            .sum();
        Self {
            input_images: u32::try_from(references.len()).unwrap_or(u32::MAX),
            input_pixels,
            ..self
        }
    }
}

/// The waits between polls of an accepted job: short at first, since most
/// finish in seconds, then longer, until the deadline.
pub(super) struct Backoff {
    next: Duration,
    until: Instant,
}

impl Backoff {
    pub(super) fn new() -> Self {
        Self::starting_at(Instant::now())
    }

    fn starting_at(now: Instant) -> Self {
        Self {
            next: FIRST_POLL,
            until: now + POLL_DEADLINE,
        }
    }

    /// The next wait, or `None` once it would end past the deadline.
    fn step(&mut self, now: Instant) -> Option<Duration> {
        let wait = self.next;
        (now + wait <= self.until).then(|| {
            self.next = wait.mul_f64(POLL_GROWTH).min(LONGEST_POLL);
            wait
        })
    }

    pub(super) async fn wait(&mut self) -> Result<(), AgentError> {
        let wait = self.step(Instant::now()).ok_or(AgentError::Timeout {
            secs: POLL_DEADLINE.as_secs(),
        })?;
        Timer::after(wait).await;
        Ok(())
    }
}

/// A string field of a JSON object, if present and not empty.
pub(super) fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str().filter(|text| !text.is_empty())
}

/// `warning` alone when the request set an option the backend ignores.
pub(super) fn ignored(set: bool, warning: &str) -> Vec<String> {
    set.then(|| warning.to_owned()).into_iter().collect()
}

/// A count field as `u32`, saturating.
pub(super) fn count(value: &Value, key: &str) -> u32 {
    value
        .get(key)
        .and_then(Value::as_u64)
        .map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use serde_json::json;
    use test_case::test_case;

    use super::{
        Backoff, FIRST_POLL, LONGEST_POLL, POLL_DEADLINE, POLL_GROWTH, count, decode_base64, image,
        text,
    };
    use crate::images::ImageUsage;
    use crate::types::ImageMediaType;

    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    #[test]
    fn returned_bytes_carry_their_type_and_size() {
        let generated = image(
            decode_base64(PNG_1X1).unwrap(),
            "model",
            ImageUsage::default(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(generated.media_type, ImageMediaType::Png);
        assert_eq!(generated.usage.output_pixels, 1);
        assert_eq!(generated.usage.images, 1);
    }

    #[test]
    fn an_error_page_is_not_an_image() {
        assert!(
            image(
                b"<html>".to_vec(),
                "model",
                ImageUsage::default(),
                Vec::new()
            )
            .is_err()
        );
    }

    #[test_case(json!({"n": 3}), 3; "present")]
    #[test_case(json!({"n": "3"}), 0; "not_a_number")]
    #[test_case(json!({}), 0; "missing")]
    fn counts_default_to_zero(value: serde_json::Value, expected: u32) {
        assert_eq!(count(&value, "n"), expected);
    }

    #[test]
    fn polls_grow_to_a_ceiling_and_stop_at_the_deadline() {
        let start = Instant::now();
        let mut backoff = Backoff::starting_at(start);
        let mut now = start;
        let mut waits = Vec::new();
        while let Some(wait) = backoff.step(now) {
            waits.push(wait);
            now += wait;
        }
        assert_eq!(waits[0], FIRST_POLL);
        assert_eq!(waits[1], FIRST_POLL.mul_f64(POLL_GROWTH));
        assert_eq!(waits.iter().max(), Some(&LONGEST_POLL));
        assert!(now <= start + POLL_DEADLINE);
        assert!(now + LONGEST_POLL > start + POLL_DEADLINE);
    }

    #[test]
    fn empty_text_is_absent() {
        assert_eq!(text(&json!({"url": ""}), "url"), None);
        assert_eq!(text(&json!({"url": "u"}), "url"), Some("u"));
    }
}
