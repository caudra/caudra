//! A guess at the language of a new file's text, for the web UI to highlight
//! it before the file has a name. The model is the server's own, whichever node
//! the file is later saved on, so the route sits beside `/api/info`.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use http::StatusCode;
use serde::Serialize;

use crate::link::spawn_blocking;
use crate::routes::AppState;

pub(crate) const DETECT_LANGUAGE_PATH: &str = "/api/detect-language";
/// The window betlang's model reads.
const MAX_TEXT_BYTES: usize = 4096;
/// The model's scores are not calibrated: below these, a guess is wrong too often to show.
const MIN_PROBABILITY: f32 = 0.8;
const MIN_LEAD: f32 = 0.2;
const DETECTION_FAILED: &str = "the language could not be detected\n";

#[derive(Serialize)]
struct Detected {
    /// betlang's slug, such as `python`; `None` when the model is unsure.
    language: Option<&'static str>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(
        DETECT_LANGUAGE_PATH,
        post(detect_language).layer(DefaultBodyLimit::max(MAX_TEXT_BYTES)),
    )
}

/// `POST /api/detect-language`: the language of the text in the body, at most
/// `MAX_TEXT_BYTES`, when the model is sure of it.
async fn detect_language(text: Bytes) -> Response {
    let bytes = text.len();
    match spawn_blocking(move || confident(&text)).await {
        Ok(language) => {
            tracing::debug!(bytes, language, "detected a language");
            Json(Detected { language }).into_response()
        }
        Err(error) => {
            tracing::error!(%error, bytes, "language detection failed");
            (StatusCode::INTERNAL_SERVER_ERROR, DETECTION_FAILED).into_response()
        }
    }
}

fn confident(text: &[u8]) -> Option<&'static str> {
    let detection = betlang::detect(text);
    let mut ranked = detection.top_languages();
    let (best, language) = ranked.next()?;
    let runner_up = ranked.next().map_or(0.0, |(probability, _)| probability);
    (best >= MIN_PROBABILITY && best - runner_up >= MIN_LEAD).then_some(language.slug())
}

#[cfg(test)]
mod tests {
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{DETECT_LANGUAGE_PATH, MAX_TEXT_BYTES};
    use crate::test_server::{Reply, TestServer};

    const PYTHON: &str = r#"import json
import sys
from pathlib import Path


class Inventory:
    def __init__(self, path):
        self.path = Path(path)
        self.items = {}

    def load(self):
        with self.path.open() as handle:
            self.items = json.load(handle)
        return self

    def total(self):
        return sum(item["count"] * item["price"] for item in self.items.values())

    def missing(self):
        return [name for name, item in self.items.items() if item["count"] == 0]


def main(argv):
    inventory = Inventory(argv[1]).load()
    print(f"total: {inventory.total():.2f}")
    for name in inventory.missing():
        print(f"out of stock: {name}")


if __name__ == "__main__":
    main(sys.argv)
"#;
    const PYTHON_SLUG: &str = "python";
    const TOO_SHORT: &str = "x";

    fn post(server: &TestServer, body: impl Into<reqwest::Body>) -> Reply {
        let token = server.device_token();
        server.send(Method::POST, DETECT_LANGUAGE_PATH, |request| {
            request.bearer_auth(token).body(body)
        })
    }

    #[test_case(PYTHON, json!(PYTHON_SLUG) ; "code it is sure of")]
    #[test_case(TOO_SHORT, Value::Null ; "too short to tell")]
    #[test_case("", Value::Null ; "empty")]
    fn detection_names_the_language_only_when_sure(text: &'static str, language: Value) {
        let server = TestServer::start();

        let reply = post(&server, text);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let detected: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(detected, json!({ "language": language }));
    }

    #[test]
    fn text_past_the_model_window_is_refused() {
        let server = TestServer::start();

        let reply = post(&server, "a".repeat(MAX_TEXT_BYTES + 1));

        assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn detection_needs_a_signed_in_device() {
        let server = TestServer::start();

        let reply = server.send(Method::POST, DETECT_LANGUAGE_PATH, |request| {
            request.body(PYTHON)
        });

        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
}
