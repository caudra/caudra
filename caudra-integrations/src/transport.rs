//! One HTTP exchange with a service, behind a trait so tests and the browser
//! end-to-end runs answer without a network. [`HttpTransport`] is the real
//! one: proxied as Caudra's own traffic is, bounded in time and size, and
//! never following a redirect itself.

use std::io::Read;
use std::ops::Range;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use caudra_config::proxy_route;
use caudra_proxy::{ProxyRoute, user_agent};
use isahc::config::{Configurable, RedirectPolicy};
use isahc::http::header::{
    ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, IF_NONE_MATCH, USER_AGENT,
};
use isahc::http::{HeaderValue, Method as HttpMethod};
use isahc::{Body, HttpClient};
use serde::Serialize;
use thiserror::Error;
use url::Url;

use crate::IntegrationError;
use crate::connection::Secret;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The most a JSON answer may hold. Listing pages and comparisons stay well
/// under it.
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const JSON_CONTENT_TYPE: &str = "application/json";
const STATUS_OK: u16 = 200;
const STATUS_NOT_MODIFIED: u16 = 304;
const SUCCESS: Range<u16> = 200..300;
const BASE_SEPARATOR: char = '/';

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }

    fn http(self) -> HttpMethod {
        match self {
            Self::Get => HttpMethod::GET,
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
    /// The whole `Authorization` value.
    pub authorization: Option<Secret>,
    pub if_none_match: Option<String>,
    /// A JSON body.
    pub body: Option<Vec<u8>>,
    pub max_body: usize,
    /// Whether the answer may be kept and revalidated: reads only.
    pub cacheable: bool,
}

impl Request {
    pub fn get(url: Url, accept: &'static str) -> Self {
        Self {
            method: Method::Get,
            url,
            accept,
            headers: &[],
            authorization: None,
            if_none_match: None,
            body: None,
            max_body: MAX_JSON_BYTES,
            cacheable: true,
        }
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

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportError {
    #[error("{0}")]
    Unreachable(String),
    #[error("the answer is larger than {0} bytes")]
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

/// isahc clients by proxy route: each keeps its own connection pool and
/// thread, so one is made per route rather than per request.
#[derive(Default)]
pub struct HttpTransport {
    clients: Mutex<Vec<(ProxyRoute, HttpClient)>>,
}

impl HttpTransport {
    fn client(&self, route: ProxyRoute) -> Result<HttpClient, TransportError> {
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, client)) = clients.iter().find(|(known, _)| *known == route) {
            return Ok(client.clone());
        }
        let client = route
            .apply(HttpClient::builder())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect_policy(RedirectPolicy::None)
            .build()
            .map_err(|error| TransportError::Unreachable(error.to_string()))?;
        clients.push((route, client.clone()));
        Ok(client)
    }
}

impl Transport for HttpTransport {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let client = self.client(proxy_route(&request.url))?;
        let mut builder = isahc::Request::builder()
            .method(request.method.http())
            .uri(request.url.as_str())
            .header(ACCEPT, request.accept)
            .header(USER_AGENT, user_agent());
        for (name, value) in request.headers {
            builder = builder.header(*name, *value);
        }
        if let Some(authorization) = &request.authorization {
            let mut value = HeaderValue::from_str(authorization.expose()).map_err(|_| {
                TransportError::Unreachable("the credential is not a valid header".to_owned())
            })?;
            value.set_sensitive(true);
            builder = builder.header(AUTHORIZATION, value);
        }
        if let Some(etag) = &request.if_none_match {
            builder = builder.header(IF_NONE_MATCH, etag.as_str());
        }
        let body = match &request.body {
            Some(body) => {
                builder = builder.header(CONTENT_TYPE, JSON_CONTENT_TYPE);
                Body::from(body.clone())
            }
            None => Body::empty(),
        };
        let built = builder
            .body(body)
            .map_err(|error| TransportError::Unreachable(error.to_string()))?;
        let response = client
            .send(built)
            .map_err(|error| TransportError::Unreachable(error.to_string()))?;
        let declared = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok())
            .and_then(|length| length.parse::<usize>().ok());
        if declared.is_some_and(|length| length > request.max_body) {
            return Err(TransportError::TooLarge(request.max_body));
        }
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
            })
            .collect();
        let mut body = Vec::new();
        response
            .into_body()
            .take(request.max_body as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|error| TransportError::Unreachable(error.to_string()))?;
        if body.len() > request.max_body {
            return Err(TransportError::TooLarge(request.max_body));
        }
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const ENTERPRISE_BASE: &str = "https://ghe.example.com/api/v3";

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
