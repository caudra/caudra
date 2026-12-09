//! A connection test for a decision endpoint: one fixed question about a
//! public fact, sent the way the endpoint's protocol takes it.

use std::time::{Duration, Instant};

use caudra_config::decisions::DecisionEndpoint;
use caudra_decision::wire::{Answer, Question, QuestionType};
use caudra_decision::{DecisionEngine, DecisionError, DecisionRequest};
use serde_json::json;
use tracing::{info, warn};

use super::{DecisionsError, http_client};

/// How long a connection test waits for its answer.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const TEST_QUESTION: &str = "statement_is_true";
const TEST_STATEMENT: &str = "Paris is the capital of France.";
const TEST_INSTRUCTIONS: &str = "Is the sentence in `statement` true?";

/// What a successful connection test saw, for the model the endpoint is
/// configured with. The model a reply names is never repeated: a server can
/// put anything there.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionProbe {
    pub latency: Duration,
    /// The probability the endpoint gave that a true sentence is true.
    pub probability: f64,
}

/// Asks `endpoint` one fixed question about a public fact, sending exactly
/// `api_key`: the caller decides which key may go to this endpoint.
pub async fn test_decision_endpoint(
    endpoint: &DecisionEndpoint,
    api_key: Option<&str>,
) -> Result<DecisionProbe, DecisionsError> {
    let client = http_client(endpoint, api_key)?.with_images(false);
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
                probability,
            })
        });
    match &result {
        Ok(probe) => {
            info!(endpoint = %endpoint.name, model = %endpoint.model, latency_ms = probe.latency.as_millis(), probability = probe.probability, "decision endpoint test passed");
        }
        Err(error) => warn!(endpoint = %endpoint.name, %error, "decision endpoint test failed"),
    }
    Ok(result?)
}

pub(super) fn test_request(model: &str) -> DecisionRequest {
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
pub(super) mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    use caudra_config::decisions::{DecisionEndpoint, DecisionProtocol};
    use caudra_decision::DecisionError;
    use caudra_providers::copilot_decisions::decision_headers;
    use serde_json::{Value, json};
    use test_case::test_case;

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
    const REFUSED: &str = "this key was refused:";
    const COPILOT_DECISIONS_MODEL: &str = "gpt-6-luna-decisions";
    const COPILOT_SYSTEM_ONE_MODEL: &str = "microsoft-decision-1";
    const COPILOT_DECISIONS_PATH: &str = "/v1/decisions";
    const COPILOT_SYSTEM_ONE_PATH: &str = "/v1/systemone";

    /// A server that answers one request with `status` and `body`, at the
    /// base URL it returns, and hands over the request it read.
    pub(in crate::decisions) fn serve(status: u16, body: &str) -> (String, Receiver<String>) {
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
        let (base_url, requests) = serve(status, body);
        let result = smol::block_on(test_decision_endpoint(&endpoint(&base_url), Some(KEY)));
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
    fn a_key_an_error_body_echoes_never_comes_back() {
        let body = json!({"error": {"message": format!("{REFUSED} {KEY}"), "key": KEY}});
        let (result, _request) = test(STATUS_UNAUTHORIZED, &body.to_string());
        let error = result.unwrap_err().to_string();
        assert!(error.contains(&STATUS_UNAUTHORIZED.to_string()), "{error}");
        assert!(error.contains(REFUSED), "{error}");
        assert!(!error.contains(KEY), "{error}");
    }

    #[test_case(COPILOT_DECISIONS_MODEL, COPILOT_DECISIONS_PATH; "decisions")]
    #[test_case(COPILOT_SYSTEM_ONE_MODEL, COPILOT_SYSTEM_ONE_PATH; "system_one")]
    fn a_copilot_test_goes_to_the_wire_of_its_model_with_copilot_headers(model: &str, path: &str) {
        let (base_url, requests) = serve(STATUS_OK, "{}");
        let mut endpoint = DecisionEndpoint::new(
            "copilot",
            DecisionProtocol::Copilot,
            base_url.parse().unwrap(),
        );
        endpoint.model = model.into();
        let _ = smol::block_on(test_decision_endpoint(&endpoint, Some(KEY)));
        let request = requests.recv_timeout(TEST_TIMEOUT).unwrap();
        assert!(request.starts_with(&format!("POST {path} ")), "{request}");
        let headers = request.to_ascii_lowercase();
        for (name, value) in decision_headers() {
            assert!(
                headers.contains(&format!("{name}: {}", value.to_ascii_lowercase())),
                "{name} missing: {request}"
            );
        }
        assert!(headers.contains(&format!("authorization: bearer {KEY}")));
        let sent: Value = serde_json::from_str(&request[request.find('{').unwrap()..]).unwrap();
        assert_eq!(sent["model"], model);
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
