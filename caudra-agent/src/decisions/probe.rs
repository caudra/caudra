//! A connection test for a decision endpoint: one fixed question about a
//! public fact, sent the way the endpoint's protocol takes it.

use std::time::{Duration, Instant};

use caudra_config::decisions::DecisionEndpoint;
use caudra_decision::wire::{Answer, Question, QuestionType};
use caudra_decision::{DecisionEngine, DecisionError, DecisionRequest};
use caudra_storage::StateDir;
use serde_json::json;
use tracing::{info, warn};

use super::{DecisionsError, endpoint_api_key, http_client};

/// How long a connection test waits for its answer.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(30);
const TEST_QUESTION: &str = "statement_is_true";
const TEST_STATEMENT: &str = "Paris is the capital of France.";
const TEST_INSTRUCTIONS: &str = "Is the sentence in `statement` true?";

/// What a successful connection test saw.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionProbe {
    pub latency: Duration,
    /// The model the endpoint said answered.
    pub model: String,
    /// The probability the endpoint gave that a true sentence is true.
    pub probability: f64,
}

/// Asks `endpoint` one fixed question about a public fact. A nonblank
/// `api_key` is tried in place of the saved or environment key, so a form
/// can test before saving.
pub async fn test_decision_endpoint(
    state_dir: &StateDir,
    endpoint: &DecisionEndpoint,
    api_key: Option<&str>,
) -> Result<DecisionProbe, DecisionsError> {
    let api_key = match api_key.map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) => Some(key.to_owned()),
        None => endpoint_api_key(endpoint, state_dir)?.map(|key| key.value),
    };
    let client = http_client(endpoint, api_key.as_deref())?.with_images(false);
    let started = Instant::now();
    let result = client
        .decide(&test_request(&endpoint.model), started + TEST_TIMEOUT)
        .await
        .and_then(|response| {
            let probability = match response.answers.get(TEST_QUESTION) {
                Some(Answer::Noul(answer)) => answer.noul,
                _ => return Err(DecisionError::Invalid("the test question has no answer")),
            };
            Ok(DecisionProbe {
                latency: started.elapsed(),
                model: response.model,
                probability,
            })
        });
    match &result {
        Ok(probe) => {
            info!(endpoint = %endpoint.name, model = %probe.model, latency_ms = probe.latency.as_millis(), probability = probe.probability, "decision endpoint test passed");
        }
        Err(error) => warn!(endpoint = %endpoint.name, %error, "decision endpoint test failed"),
    }
    Ok(result?)
}

fn test_request(model: &str) -> DecisionRequest {
    DecisionRequest {
        model: model.into(),
        state: json!({"statement": TEST_STATEMENT}),
        questions: [(
            TEST_QUESTION.into(),
            Question {
                kind: QuestionType::Noul,
                instructions: TEST_INSTRUCTIONS.into(),
                criteria: None,
            },
        )]
        .into(),
        images: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    use caudra_config::decisions::{DecisionEndpoint, DecisionProtocol};
    use caudra_decision::DecisionError;
    use caudra_storage::StateDir;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::{
        DecisionProbe, TEST_QUESTION, TEST_STATEMENT, TEST_TIMEOUT, test_decision_endpoint,
        test_request,
    };
    use crate::decisions::DecisionsError;

    const MODEL: &str = "jev-test";
    const KEY: &str = "decision-test-key-not-a-secret";
    const PROBABILITY: f64 = 0.97;
    const STATUS_OK: u16 = 200;
    const STATUS_UNAUTHORIZED: u16 = 401;

    fn serve(status: u16, body: &str) -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let reply = format!(
            "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (sent, received) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
                request.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(&String::from_utf8(body).unwrap());
            stream.write_all(reply.as_bytes()).unwrap();
            sent.send(request).unwrap();
        });
        (base_url, received)
    }

    fn endpoint(base_url: &str) -> DecisionEndpoint {
        let mut endpoint = DecisionEndpoint::new(
            "local",
            DecisionProtocol::TypeSafe,
            base_url.parse().unwrap(),
        );
        endpoint.model = MODEL.into();
        endpoint
    }

    fn test(status: u16, body: &str) -> (Result<DecisionProbe, DecisionsError>, String) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let (base_url, requests) = serve(status, body);
        let result = smol::block_on(test_decision_endpoint(
            &dir,
            &endpoint(&base_url),
            Some(KEY),
        ));
        (result, requests.recv_timeout(TEST_TIMEOUT).unwrap())
    }

    #[test]
    fn the_test_question_is_a_valid_request() {
        test_request(MODEL).validate().unwrap();
    }

    #[test]
    fn a_test_asks_the_fixed_question_and_reports_the_answer() {
        let reply = json!({
            "model": MODEL,
            "answers": {TEST_QUESTION: {"type": "noul", "noul": PROBABILITY}},
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });
        let (result, request) = test(STATUS_OK, &reply.to_string());
        let probe = result.unwrap();
        assert_eq!(probe.model, MODEL);
        assert_eq!(probe.probability, PROBABILITY);
        assert!(
            request
                .to_ascii_lowercase()
                .contains(&format!("authorization: bearer {KEY}"))
        );
        let sent: Value = serde_json::from_str(&request[request.find('{').unwrap()..]).unwrap();
        assert_eq!(sent["state"]["statement"], TEST_STATEMENT);
        assert_eq!(sent["model"], MODEL);
    }

    #[test]
    fn an_http_error_keeps_its_status() {
        let (result, _request) = test(STATUS_UNAUTHORIZED, "{}");
        let error = result.unwrap_err();
        assert!(
            matches!(error, DecisionsError::Engine(DecisionError::Http { status, .. }) if status == STATUS_UNAUTHORIZED),
            "{error}"
        );
    }

    #[test]
    fn a_reply_without_the_answer_is_invalid() {
        let (result, _request) = test(STATUS_OK, "{}");
        let error = result.unwrap_err();
        assert!(
            matches!(error, DecisionsError::Engine(DecisionError::Invalid(_))),
            "{error}"
        );
    }
}
