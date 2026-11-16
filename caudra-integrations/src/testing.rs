//! A transport that answers from replies a test sets up and records what it
//! was sent. A read whose `If-None-Match` names the ETag of its reply gets a
//! 304, as a service answers it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;

use crate::connection::{Connection, Credential, Host, Http, RequestPolicy, Secret};
use crate::transport::{Method, Request, Response, Transport, TransportError};

pub(crate) const TOKEN: &str = "ghp_canary4711";
pub(crate) const TOKEN_FIELD: &str = "token";
pub(crate) const CONNECTION_ID: &str = "conn_01j2jxsb4pex5vsjsg42ctg1bz";
const ETAG: &str = "etag";
const OPERATION_FIELD: &str = "operationName";
const OPERATION_MARK: char = '#';
const METHOD_MARK: char = ' ';
const OK: u16 = 200;
const NOT_MODIFIED: u16 = 304;
const NOT_FOUND: u16 = 404;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sent {
    pub method: Method,
    pub url: String,
    pub operation: Option<String>,
    pub authorization: Option<String>,
    pub credential_header: &'static str,
    pub if_none_match: Option<String>,
    pub body: Option<Value>,
    pub forwarded: Vec<(&'static str, String)>,
}

#[derive(Default)]
pub(crate) struct Fake {
    replies: Mutex<Vec<(String, Response)>>,
    /// Answers used once each, in order, before any lasting reply.
    once: Mutex<Vec<(String, Response)>>,
    sent: Mutex<Vec<Sent>>,
}

impl Fake {
    /// Answers `url`, or the GraphQL `operation` posted to it, with `status`
    /// and `body`, every time it is asked.
    pub(crate) fn reply(&self, url: &str, status: u16, headers: &[(&str, &str)], body: Vec<u8>) {
        self.replies.lock().unwrap().push((
            url.to_owned(),
            Response {
                status,
                headers: headers
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
                body,
            },
        ));
    }

    pub(crate) fn json(&self, url: &str, body: &Value) {
        self.reply(url, OK, &[], body.to_string().into_bytes());
    }

    pub(crate) fn operation(&self, url: &str, operation: &str, body: &Value) {
        self.json(&format!("{url}{OPERATION_MARK}{operation}"), body);
    }

    /// Answers only `method` requests to `url`, before any reply to `url`
    /// alone.
    pub(crate) fn method_reply(&self, method: Method, url: &str, status: u16, body: &Value) {
        self.reply(
            &format!("{}{METHOD_MARK}{url}", method.as_str()),
            status,
            &[],
            body.to_string().into_bytes(),
        );
    }

    /// Answers only `method` requests to `url` with `headers` and no body,
    /// before any reply to `url` alone.
    pub(crate) fn method_headers(&self, method: Method, url: &str, headers: &[(&str, &str)]) {
        self.reply(
            &format!("{}{METHOD_MARK}{url}", method.as_str()),
            OK,
            headers,
            Vec::new(),
        );
    }

    /// Answers the next request to `url` with `body`, once, before any
    /// lasting reply to it.
    pub(crate) fn json_once(&self, url: &str, body: &Value) {
        self.once.lock().unwrap().push((
            url.to_owned(),
            Response {
                status: OK,
                headers: Vec::new(),
                body: body.to_string().into_bytes(),
            },
        ));
    }

    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }
}

impl Transport for Fake {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let body = request
            .body
            .as_deref()
            .and_then(|body| serde_json::from_slice::<Value>(body).ok());
        let operation = body
            .as_ref()
            .and_then(|body| body.get(OPERATION_FIELD)?.as_str().map(str::to_owned));
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Sent {
                method: request.method,
                url: request.url.to_string(),
                operation: operation.clone(),
                authorization: request
                    .authorization
                    .as_ref()
                    .map(|secret| secret.expose().to_owned()),
                credential_header: request.credential_header,
                if_none_match: request.if_none_match.clone(),
                body,
                forwarded: request.forwarded.clone(),
            });
        let key = match &operation {
            Some(operation) => format!("{}{OPERATION_MARK}{operation}", request.url),
            None => request.url.to_string(),
        };
        let method_key = format!("{}{METHOD_MARK}{key}", request.method.as_str());
        let mut once = self.once.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(position) = once.iter().position(|(url, _)| *url == key) {
            return Ok(once.remove(position).1);
        }
        drop(once);
        let replies = self.replies.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((_, response)) = replies
            .iter()
            .find(|(url, _)| *url == method_key)
            .or_else(|| replies.iter().find(|(url, _)| *url == key))
        else {
            return Ok(Response {
                status: NOT_FOUND,
                headers: Vec::new(),
                body: Vec::new(),
            });
        };
        if response.body.len() > request.max_body {
            return Err(TransportError::TooLarge(request.max_body));
        }
        if request.if_none_match.is_some()
            && request.if_none_match.as_deref() == response.header(ETAG)
        {
            return Ok(Response {
                status: NOT_MODIFIED,
                headers: response.headers.clone(),
                body: Vec::new(),
            });
        }
        Ok(response.clone())
    }
}

pub(crate) fn http(fake: &Arc<Fake>) -> Http {
    Http::standard(Arc::clone(fake) as Arc<dyn Transport>)
}

/// The default policy, with answers fresh for `fresh_for`.
pub(crate) fn fresh_for(fresh_for: Duration) -> RequestPolicy {
    RequestPolicy {
        fresh_for,
        ..RequestPolicy::DEFAULT
    }
}

/// A connection to `host` holding [`TOKEN`], answered by `fake`, that
/// revalidates every read.
pub(crate) fn connection(fake: &Arc<Fake>, host: &str) -> Connection {
    Connection::new(
        CONNECTION_ID.to_owned(),
        Host::parse(host).unwrap(),
        Credential::new([(TOKEN_FIELD.to_owned(), Secret::new(TOKEN.to_owned()))].into()),
        http(fake),
        fresh_for(Duration::ZERO),
    )
}
