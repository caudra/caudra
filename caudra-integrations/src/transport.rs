//! One HTTP exchange with a service, behind a trait so tests and the browser
//! end-to-end runs answer without a network. [`HttpTransport`] is the real
//! one: proxied as Caudra's own traffic is, bounded in time and size, and
//! never following a redirect itself.

#[cfg(debug_assertions)]
use std::env;
use std::fmt;
use std::io::{Cursor, Read};
use std::ops::Range;
#[cfg(debug_assertions)]
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use caudra_config::proxy_route;
use caudra_proxy::{ProxyRoute, client};
use futures_lite::io::BlockOn;
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue, IF_NONE_MATCH,
};
#[cfg(debug_assertions)]
use reqwest::{Certificate, ClientBuilder};
use reqwest::{Client, Method as HttpMethod, Response as HttpResponse};
use serde::Serialize;
use thiserror::Error;
use url::Url;

use crate::IntegrationError;
use crate::connection::Secret;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one streamed answer may take, as long as a remote-media ticket
/// lasts: a video plays through, and a stalled one ends.
const STREAM_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// A streamed body reaches the browser as the service sent it, so its
/// length and byte ranges stay true.
const IDENTITY: &str = "identity";
/// The most a JSON answer may hold. Listing pages and comparisons stay well
/// under it.
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const JSON_CONTENT_TYPE: &str = "application/json";
const STATUS_OK: u16 = 200;
const STATUS_NOT_MODIFIED: u16 = 304;
const SUCCESS: Range<u16> = 200..300;
const BASE_SEPARATOR: char = '/';
pub const AUTHORIZATION_HEADER: &str = "authorization";
/// A PEM file of the one certificate authority a debug build trusts in
/// place of the system's.
#[cfg(debug_assertions)]
pub const CA_FILE_VAR: &str = "CAUDRA_INTEGRATIONS_CA_FILE";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }

    fn http(self) -> HttpMethod {
        match self {
            Self::Get => HttpMethod::GET,
            Self::Head => HttpMethod::HEAD,
            Self::Post => HttpMethod::POST,
            Self::Put => HttpMethod::PUT,
            Self::Patch => HttpMethod::PATCH,
            Self::Delete => HttpMethod::DELETE,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: Url,
    pub accept: &'static str,
    /// Extra headers a service asks every request to carry.
    pub headers: &'static [(&'static str, &'static str)],
    /// The whole value of the header that carries the credential.
    pub authorization: Option<Secret>,
    /// The header `authorization` goes in: `Authorization` unless a service
    /// takes its credential in a header of its own.
    pub credential_header: &'static str,
    pub if_none_match: Option<String>,
    /// A JSON body.
    pub body: Option<Vec<u8>>,
    pub max_body: usize,
    /// Whether the answer may be kept and revalidated: reads only.
    pub cacheable: bool,
    /// Range and revalidation headers a browser sent, passed on as they are.
    pub forwarded: Vec<(&'static str, String)>,
    /// Headers an app set, already checked. Each replaces `accept`, a header
    /// in `headers` or the JSON content type of the same name.
    pub extra: Vec<(String, String)>,
}

impl Request {
    pub fn get(url: Url, accept: &'static str) -> Self {
        Self {
            method: Method::Get,
            url,
            accept,
            headers: &[],
            authorization: None,
            credential_header: AUTHORIZATION_HEADER,
            if_none_match: None,
            body: None,
            max_body: MAX_JSON_BYTES,
            cacheable: true,
            forwarded: Vec::new(),
            extra: Vec::new(),
        }
    }

    /// Whether an app set the header `name`.
    pub fn sets(&self, name: &str) -> bool {
        self.extra
            .iter()
            .any(|(set, _)| set.eq_ignore_ascii_case(name))
    }

    /// A request with a JSON body, which is never cached unless `cacheable`
    /// says it only reads, as a GraphQL query does.
    pub fn json(
        method: Method,
        url: Url,
        accept: &'static str,
        body: &impl Serialize,
    ) -> Result<Self, IntegrationError> {
        let body = serde_json::to_vec(body)
            .map_err(|error| IntegrationError::Invalid(error.to_string()))?;
        Ok(Self {
            method,
            body: Some(body),
            cacheable: false,
            ..Self::get(url, accept)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Names lowercase.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn is_success(&self) -> bool {
        SUCCESS.contains(&self.status)
    }

    pub fn is_not_modified(&self) -> bool {
        self.status == STATUS_NOT_MODIFIED
    }

    /// A kept answer replayed: the status it had and its headers.
    pub fn ok(headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            status: STATUS_OK,
            headers,
            body,
        }
    }
}

/// An answer whose body is read as it arrives, undecoded.
pub struct StreamResponse {
    pub status: u16,
    /// Names lowercase.
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

impl StreamResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl From<Response> for StreamResponse {
    fn from(response: Response) -> Self {
        Self {
            status: response.status,
            headers: response.headers,
            body: Box::new(Cursor::new(response.body)),
        }
    }
}

impl fmt::Debug for StreamResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StreamResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportError {
    #[error("{0}")]
    Unreachable(String),
    #[error("The answer is larger than {0} bytes")]
    TooLarge(usize),
}

impl From<TransportError> for IntegrationError {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Unreachable(_) => Self::Unreachable(error.to_string()),
            TransportError::TooLarge(_) => Self::TooLarge(error.to_string()),
        }
    }
}

pub trait Transport: Send + Sync {
    fn send(&self, request: &Request) -> Result<Response, TransportError>;

    /// One exchange whose body is read as it arrives. A transport that
    /// holds its answers whole streams what `send` answers.
    fn stream(&self, request: &Request) -> Result<StreamResponse, TransportError> {
        self.send(request).map(StreamResponse::from)
    }
}

/// The root a service's API lives under. A request URL is built only by
/// appending segments to it, so it never leaves the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiBase(Url);

impl ApiBase {
    pub fn parse(base: &str) -> Result<Self, IntegrationError> {
        let url = Url::parse(base.trim_end_matches(BASE_SEPARATOR))
            .map_err(|error| IntegrationError::Invalid(error.to_string()))?;
        if url.cannot_be_a_base() || url.query().is_some() || url.fragment().is_some() {
            return Err(IntegrationError::Invalid(format!(
                "{base} cannot be an API root"
            )));
        }
        Ok(Self(url))
    }

    /// Each segment is percent-encoded, a `/` in it too.
    pub fn url<'a>(
        &self,
        segments: impl IntoIterator<Item = &'a str>,
        query: &[(&str, &str)],
    ) -> Url {
        let mut url = self.0.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        url
    }

    pub fn root(&self) -> &Url {
        &self.0
    }

    /// Whether `url` lies under this root, on the same origin.
    pub fn admits(&self, url: &Url) -> bool {
        let root = self.0.path().trim_end_matches(BASE_SEPARATOR);
        url.origin() == self.0.origin()
            && url
                .path()
                .strip_prefix(root)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(BASE_SEPARATOR))
    }
}

/// Each proxy route has its own connection pool.
#[derive(Default)]
pub struct HttpTransport {
    clients: Mutex<Vec<(ProxyRoute, Client)>>,
}

impl HttpTransport {
    fn client(&self, route: ProxyRoute) -> Result<Client, TransportError> {
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, client)) = clients.iter().find(|(known, _)| *known == route) {
            return Ok(client.clone());
        }
        let builder = client::builder(&route)
            .map_err(unreachable)?
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT);
        #[cfg(debug_assertions)]
        let builder = trusting_test_ca(builder)?;
        let client = builder
            .build()
            .map_err(|error| TransportError::Unreachable(error.to_string()))?;
        clients.push((route, client.clone()));
        Ok(client)
    }

    /// Sends `request` through the client for its URL's proxy route and
    /// answers once the headers arrived, refusing a body declared larger
    /// than `max_body`. A `HEAD` answer declares the length of a body it
    /// never sends. A streamed exchange asks for the body undecoded.
    async fn exchange(
        &self,
        request: &Request,
        streamed: bool,
    ) -> Result<StreamResponse, TransportError> {
        let client = self.client(proxy_route(&request.url))?;
        let mut builder = client.request(request.method.http(), request.url.clone());
        if !request.sets(ACCEPT.as_str()) {
            builder = builder.header(ACCEPT, request.accept);
        }
        if streamed {
            builder = builder
                .header(ACCEPT_ENCODING, IDENTITY)
                .timeout(STREAM_TIMEOUT);
        }
        for (name, value) in request.headers {
            if !request.sets(name) {
                builder = builder.header(*name, *value);
            }
        }
        for (name, value) in &request.forwarded {
            builder = builder.header(*name, value.as_str());
        }
        for (name, value) in &request.extra {
            builder = builder.header(name.as_str(), value.as_str());
        }
        if let Some(authorization) = &request.authorization {
            let mut value = HeaderValue::from_str(authorization.expose()).map_err(|_| {
                TransportError::Unreachable("The credential is not a valid header".to_owned())
            })?;
            value.set_sensitive(true);
            builder = builder.header(request.credential_header, value);
        }
        if let Some(etag) = &request.if_none_match {
            builder = builder.header(IF_NONE_MATCH, etag.as_str());
        }
        if let Some(body) = &request.body {
            if !request.sets(CONTENT_TYPE.as_str()) {
                builder = builder.header(CONTENT_TYPE, JSON_CONTENT_TYPE);
            }
            builder = builder.body(body.clone());
        }
        let response = builder
            .send()
            .await
            .map_err(|error| unreachable(client::describe(error)))?;
        let declared = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok())
            .and_then(|length| length.parse::<usize>().ok());
        if request.method != Method::Head
            && declared.is_some_and(|length| length > request.max_body)
        {
            return Err(TransportError::TooLarge(request.max_body));
        }
        Ok(StreamResponse {
            status: response.status().as_u16(),
            headers: header_pairs(&response),
            body: Box::new(BlockOn::new(client::response_reader(response))),
        })
    }
}

impl Transport for HttpTransport {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let response = client::block_on(self.exchange(request, false)).map_err(unreachable)??;
        let mut body = Vec::new();
        response
            .body
            .take(request.max_body as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|error| TransportError::Unreachable(error.to_string()))?;
        if body.len() > request.max_body {
            return Err(TransportError::TooLarge(request.max_body));
        }
        Ok(Response {
            status: response.status,
            headers: response.headers,
            body,
        })
    }

    fn stream(&self, request: &Request) -> Result<StreamResponse, TransportError> {
        client::block_on(self.exchange(request, true)).map_err(unreachable)?
    }
}

/// Trusts only the certificate authority [`CA_FILE_VAR`] names, so a debug
/// build can reach a test server with a certificate of its own.
#[cfg(debug_assertions)]
fn trusting_test_ca(builder: ClientBuilder) -> Result<ClientBuilder, TransportError> {
    let Some(file) = env::var_os(CA_FILE_VAR).filter(|file| !file.is_empty()) else {
        return Ok(builder);
    };
    tracing::warn!(file = %Path::new(&file).display(), "integrations trust a test certificate authority");
    let pem = std::fs::read(file).map_err(unreachable)?;
    let certs = Certificate::from_pem_bundle(&pem).map_err(unreachable)?;
    Ok(builder.tls_certs_only(certs))
}

fn unreachable(reason: impl fmt::Display) -> TransportError {
    TransportError::Unreachable(reason.to_string())
}

fn header_pairs(response: &HttpResponse) -> Vec<(String, String)> {
    response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::env::current_exe;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::process::Command;
    use std::thread;

    use test_case::test_case;

    use super::*;

    const ENTERPRISE_BASE: &str = "https://ghe.example.com/api/v3";
    const MEDIA_TEST: &str = "transport::tests::streams_ranges_unchanged";
    const MEDIA: &[u8] = b"\x1f\x8b\x00";

    #[test]
    fn streams_ranges_unchanged() {
        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/media", origin.local_addr().unwrap())).unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            let headers: Vec<_> = BufReader::new(&socket)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .map(|line| line.to_ascii_lowercase())
                .collect();
            assert!(
                headers
                    .iter()
                    .any(|line| line == "accept-encoding: identity")
            );
            assert!(headers.iter().any(|line| line == "range: bytes=0-2"));
            write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", MEDIA.len()).unwrap();
            socket.write_all(MEDIA).unwrap();
        });
        let mut request = Request::get(url, "application/octet-stream");
        request.forwarded.push(("range", "bytes=0-2".into()));
        let mut response = HttpTransport::default().stream(&request).unwrap();
        assert_eq!(response.status, 206);
        let mut bytes = Vec::new();
        response.body.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, MEDIA);
        server.join().unwrap();
    }

    #[test]
    fn a_process_proxy_cannot_override_the_direct_media_route() {
        let output = Command::new(current_exe().unwrap())
            .args(["--exact", MEDIA_TEST])
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("http_proxy", "http://127.0.0.1:1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test_case("https://ghe.example.com/api/v3/repos/a/b", true; "under_the_root")]
    #[test_case("https://ghe.example.com/api/v3", true; "the_root")]
    #[test_case("https://ghe.example.com/api/v30/repos", false; "a_sibling_path")]
    #[test_case("https://ghe.example.com/other", false; "outside_the_root")]
    #[test_case("https://evil.example.com/api/v3/repos", false; "another_host")]
    #[test_case("http://ghe.example.com/api/v3/repos", false; "another_scheme")]
    #[test_case("https://ghe.example.com:8443/api/v3/repos", false; "another_port")]
    fn a_base_admits_only_its_own_tree(url: &str, admitted: bool) {
        let base = ApiBase::parse(ENTERPRISE_BASE).unwrap();

        assert_eq!(base.admits(&Url::parse(url).unwrap()), admitted);
    }

    #[test]
    fn segments_never_climb_out_of_the_base() {
        let base = ApiBase::parse(ENTERPRISE_BASE).unwrap();

        let url = base.url(["repos", "../../evil", "a/b"], &[("ref", "x&y")]);

        assert!(base.admits(&url), "{url}");
        assert_eq!(
            url.as_str(),
            "https://ghe.example.com/api/v3/repos/..%2F..%2Fevil/a%2Fb?ref=x%26y"
        );
    }
}
