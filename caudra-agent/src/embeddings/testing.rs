//! An embedding server for tests, and a state directory whose active endpoint it is.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use caudra_config::embeddings::{EmbeddingEndpointDef, EmbeddingProtocol};
use caudra_config::providers::ProvidersConfig;
use caudra_storage::StateDir;
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use serde_json::{Value, json};
use tempfile::TempDir;

pub(crate) const ENDPOINT: &str = "local";
pub(crate) const MODEL: &str = "embed-small";
/// How the limits of a space name the model.
pub(crate) const SPEC: &str = "local/embed-small";
/// A request holding this text is refused.
pub(crate) const REFUSED_TEXT: &str = "refuse this";
pub(crate) const REFUSED_STATUS: u16 = 429;
pub(crate) const TOKENS_PER_TEXT: u64 = 3;
const CONTENT_LENGTH: &str = "content-length";

pub(crate) struct Server {
    base_url: String,
    /// The texts of each request, in the order they came.
    pub(crate) requests: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Server {
    /// Answers every text with the vector `embed` gives it.
    pub(crate) fn start(embed: fn(&str) -> Vec<f32>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::<Mutex<Vec<Vec<String>>>>::default();
        let received = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let received = Arc::clone(&received);
                thread::spawn(move || answer(stream, embed, &received));
            }
        });
        Self { base_url, requests }
    }

    /// The server as the only endpoint of `providers.toml`.
    pub(crate) fn providers(&self) -> ProvidersConfig {
        let mut providers = ProvidersConfig::default();
        providers.embeddings.insert(
            ENDPOINT.to_owned(),
            EmbeddingEndpointDef {
                protocol: EmbeddingProtocol::OpenAI,
                base_url: self.base_url.clone(),
                model: MODEL.to_owned(),
                dimensions: None,
                api_key: None,
                allow_http: None,
                usage_provider: None,
            },
        );
        providers
    }
}

/// A state directory with the server's endpoint active.
pub(crate) fn active_state() -> (TempDir, StateDir) {
    let dir = TempDir::new().unwrap();
    let state = StateDir::from_path(dir.path().to_path_buf());
    ACTIVE_EMBEDDING_ENDPOINT
        .persist(&state, Some(ENDPOINT))
        .unwrap();
    (dir, state)
}

fn answer(mut stream: TcpStream, embed: fn(&str) -> Vec<f32>, received: &Mutex<Vec<Vec<String>>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case(CONTENT_LENGTH)
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let texts: Vec<String> = serde_json::from_value(body["input"].clone()).unwrap();
    let refused = texts.iter().any(|text| text == REFUSED_TEXT);
    let data: Vec<Value> = texts
        .iter()
        .map(|text| json!({"embedding": embed(text)}))
        .collect();
    let tokens = TOKENS_PER_TEXT * texts.len() as u64;
    received.lock().unwrap().push(texts);
    let (status, reply) = match refused {
        true => (REFUSED_STATUS, json!({})),
        false => (
            200,
            json!({"data": data, "usage": {"prompt_tokens": tokens}}),
        ),
    };
    let reply = reply.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
}
