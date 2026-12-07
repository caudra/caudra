//! Requests to one connection's GitHub API. The REST and GraphQL roots come
//! from the connection's own host and nowhere else, and every URL is built
//! under them, so the token reaches no other server.

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde::de::DeserializeOwned;
use url::Url;

use super::TOKEN_FIELD;
use super::queries::Document;
use super::wire::{GraphQlError, GraphQlReply, ValidationFailure};
use crate::IntegrationError;
use crate::connection::{Connection, Host, Secret};
use crate::integration::ApiAccess;
use crate::transport::{AUTHORIZATION_HEADER, ApiBase, Method, Request, Response, StreamResponse};

const PUBLIC_HOST: &str = "github.com";
const PUBLIC_REST: &str = "https://api.github.com";
const PUBLIC_GRAPHQL: &str = "https://api.github.com/graphql";
const ENTERPRISE_REST: &str = "api/v3";
const ENTERPRISE_GRAPHQL: &str = "api/graphql";
const REST_ACCEPT: &str = "application/vnd.github+json";
const RAW_ACCEPT: &str = "application/vnd.github.raw+json";
const GRAPHQL_ACCEPT: &str = "application/json";
const HEADERS: &[(&str, &str)] = &[("x-github-api-version", "2022-11-28")];
const BEARER: &str = "Bearer";
const FRAGMENT_SEPARATOR: &str = "\n";
const RATE_LIMIT_RESET: &str = "x-ratelimit-reset";
const GRAPHQL_PAUSE: SignedDuration = SignedDuration::from_secs(60);
const NOT_FOUND_TYPE: &str = "NOT_FOUND";
const FORBIDDEN_TYPE: &str = "FORBIDDEN";
const RATE_LIMITED_TYPE: &str = "RATE_LIMITED";
const NO_TOKEN: &str = "The connection holds no token";
const OUTSIDE: &str = "The request leaves the connection's API";
const NO_DATA: &str = "GitHub answered without data";

/// The REST and GraphQL roots for `host`: GitHub's own API for github.com,
/// and the Enterprise Server paths on any other host.
pub(super) fn api_roots(host: &Host) -> Result<(ApiBase, ApiBase), IntegrationError> {
    if host.as_str() == PUBLIC_HOST {
        return Ok((
            ApiBase::parse(PUBLIC_REST)?,
            ApiBase::parse(PUBLIC_GRAPHQL)?,
        ));
    }
    Ok((
        ApiBase::parse(&format!("https://{host}/{ENTERPRISE_REST}"))?,
        ApiBase::parse(&format!("https://{host}/{ENTERPRISE_GRAPHQL}"))?,
    ))
}

/// What a raw file read answered.
pub(super) enum Raw {
    Content(Vec<u8>),
    Missing,
    TooLarge,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlRequest<'a, V> {
    query: &'a str,
    operation_name: &'a str,
    variables: &'a V,
}

pub(super) struct Api<'a> {
    connection: &'a Connection,
    rest: ApiBase,
    graphql: ApiBase,
    authorization: Secret,
}

impl<'a> Api<'a> {
    pub(super) fn new(connection: &'a Connection) -> Result<Self, IntegrationError> {
        let (rest, graphql) = api_roots(connection.host())?;
        let token = connection
            .credential()
            .field(TOKEN_FIELD)
            .ok_or_else(|| IntegrationError::Unauthorized(NO_TOKEN.to_owned()))?;
        Ok(Self {
            connection,
            rest,
            graphql,
            authorization: Secret::new(format!("{BEARER} {}", token.expose())),
        })
    }

    pub(super) fn access(self) -> ApiAccess {
        ApiAccess {
            root: self.rest,
            accept: REST_ACCEPT,
            headers: HEADERS,
            credential_header: AUTHORIZATION_HEADER,
            credential: self.authorization,
        }
    }

    pub(super) fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T, IntegrationError> {
        let url = self.rest_url(segments, query);
        decode(&self.send(Request::get(url, REST_ACCEPT))?.body)
    }

    pub(super) fn rest_url(&self, segments: &[&str], query: &[(&str, &str)]) -> Url {
        self.rest.url(segments.iter().copied(), query)
    }

    /// Streams the raw bytes of the file at `url`, which lies under the REST
    /// root, passing on `forwarded` range and revalidation headers. The
    /// token goes to the API on the first hop alone.
    pub(super) fn stream_raw(
        &self,
        url: Url,
        forwarded: &[(&'static str, String)],
    ) -> Result<StreamResponse, IntegrationError> {
        let mut request = Request::get(url, RAW_ACCEPT);
        request.max_body = usize::MAX;
        request.cacheable = false;
        request.forwarded = forwarded.to_vec();
        request.headers = HEADERS;
        request.authorization = Some(self.authorization.clone());
        self.connection.stream_api(request, &self.rest)
    }

    /// A file's bytes, read no further than `max_bytes`.
    pub(super) fn raw(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<Raw, IntegrationError> {
        let mut request = Request::get(self.rest.url(segments.iter().copied(), query), RAW_ACCEPT);
        request.max_body = max_bytes;
        match self.send(request) {
            Ok(response) => Ok(Raw::Content(response.body)),
            Err(IntegrationError::NotFound(_)) => Ok(Raw::Missing),
            Err(IntegrationError::TooLarge(_)) => Ok(Raw::TooLarge),
            Err(error) => Err(error),
        }
    }

    /// Runs a query, kept and revalidated like a REST read since it changes
    /// nothing.
    pub(super) fn query<T: DeserializeOwned, V: Serialize>(
        &self,
        document: &Document,
        variables: &V,
    ) -> Result<T, IntegrationError> {
        self.graphql(document, variables, true)
    }

    /// Runs a query past every kept answer, for a write that checks what
    /// GitHub holds right before it acts.
    pub(super) fn query_fresh<T: DeserializeOwned, V: Serialize>(
        &self,
        document: &Document,
        variables: &V,
    ) -> Result<T, IntegrationError> {
        self.graphql(document, variables, false)
    }

    /// A REST read past every kept answer.
    pub(super) fn get_fresh<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T, IntegrationError> {
        let mut request = Request::get(self.rest.url(segments.iter().copied(), query), REST_ACCEPT);
        request.cacheable = false;
        decode(&self.send(request)?.body)
    }

    /// Runs a mutation, which is never kept.
    pub(super) fn mutate<T: DeserializeOwned, V: Serialize>(
        &self,
        document: &Document,
        variables: &V,
    ) -> Result<T, IntegrationError> {
        self.graphql(document, variables, false)
    }

    /// Sends `body` to a REST path and decodes the answer.
    pub(super) fn send_json<T: DeserializeOwned>(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<T, IntegrationError> {
        let url = self.rest.url(segments.iter().copied(), &[]);
        decode(
            &self
                .send(Request::json(method, url, REST_ACCEPT, body)?)?
                .body,
        )
    }

    /// Sends `body` to a REST path and answers whatever status came back, for
    /// a write that tells some refusals apart itself.
    pub(super) fn write(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<Response, IntegrationError> {
        let url = self.rest.url(segments.iter().copied(), &[]);
        self.exchange(Request::json(method, url, REST_ACCEPT, body)?)
    }

    /// Deletes what a REST path names and answers whatever status came back.
    pub(super) fn delete(&self, segments: &[&str]) -> Result<Response, IntegrationError> {
        let mut request = Request::get(self.rest.url(segments.iter().copied(), &[]), REST_ACCEPT);
        request.method = Method::Delete;
        request.cacheable = false;
        self.exchange(request)
    }

    /// Runs a mutation whose text is built for the call, never kept.
    pub(super) fn mutate_text<T: DeserializeOwned, V: Serialize>(
        &self,
        operation: &str,
        text: &str,
        variables: &V,
    ) -> Result<T, IntegrationError> {
        self.graphql_text(operation, text, variables, false)
    }

    /// Runs a query whose text is built for the call. A part GitHub could
    /// not answer, such as a repository the credential cannot read, comes
    /// back as `null` beside the rest. Only a reply with no data at all, or a
    /// refusal of the whole query, is an error.
    pub(super) fn query_partial<T: DeserializeOwned, V: Serialize>(
        &self,
        operation: &str,
        text: &str,
        variables: &V,
    ) -> Result<T, IntegrationError> {
        let (response, reply) = self.graphql_reply::<T, V>(operation, text, variables, false)?;
        let rate_limited = reply
            .errors
            .iter()
            .any(|error| error.kind.as_deref() == Some(RATE_LIMITED_TYPE));
        match reply.data {
            Some(data) if !rate_limited => Ok(data),
            _ => Err(graphql_error(&response, reply.errors)),
        }
    }

    fn graphql<T: DeserializeOwned, V: Serialize>(
        &self,
        document: &Document,
        variables: &V,
        cacheable: bool,
    ) -> Result<T, IntegrationError> {
        let text = [document.text]
            .iter()
            .chain(document.fragments)
            .copied()
            .collect::<Vec<_>>()
            .join(FRAGMENT_SEPARATOR);
        self.graphql_text(document.operation, &text, variables, cacheable)
    }

    fn graphql_text<T: DeserializeOwned, V: Serialize>(
        &self,
        operation: &str,
        text: &str,
        variables: &V,
        cacheable: bool,
    ) -> Result<T, IntegrationError> {
        let (response, reply) =
            self.graphql_reply::<T, V>(operation, text, variables, cacheable)?;
        if !reply.errors.is_empty() {
            return Err(graphql_error(&response, reply.errors));
        }
        reply
            .data
            .ok_or_else(|| IntegrationError::Failed(NO_DATA.to_owned()))
    }

    fn graphql_reply<T: DeserializeOwned, V: Serialize>(
        &self,
        operation: &str,
        text: &str,
        variables: &V,
        cacheable: bool,
    ) -> Result<(Response, GraphQlReply<T>), IntegrationError> {
        let mut request = Request::json(
            Method::Post,
            self.graphql.root().clone(),
            GRAPHQL_ACCEPT,
            &GraphQlRequest {
                query: text,
                operation_name: operation,
                variables,
            },
        )?;
        request.cacheable = cacheable;
        let response = self.send(request)?;
        let reply = decode(&response.body)?;
        Ok((response, reply))
    }

    fn send(&self, request: Request) -> Result<Response, IntegrationError> {
        let response = self.exchange(request)?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(refusal(&response))
        }
    }

    fn exchange(&self, mut request: Request) -> Result<Response, IntegrationError> {
        if !self.rest.admits(&request.url) && !self.graphql.admits(&request.url) {
            return Err(IntegrationError::Invalid(OUTSIDE.to_owned()));
        }
        request.headers = HEADERS;
        request.authorization = Some(self.authorization.clone());
        self.connection.send(request)
    }
}

/// GitHub's own words for a refusal, or its status when it gave none.
/// GitHub's first specific reason, such as "Can not approve your own pull
/// request", else its summary, such as "Unprocessable Entity".
pub(super) fn refusal_message(response: &Response) -> String {
    serde_json::from_slice::<ValidationFailure>(&response.body)
        .ok()
        .and_then(|failure| {
            let reason = failure.reasons().next().map(str::to_owned);
            reason.or(failure.message)
        })
        .unwrap_or_else(|| format!("GitHub answered {}", response.status))
}

fn refusal(response: &Response) -> IntegrationError {
    IntegrationError::from_status(response.status, refusal_message(response))
}

pub(super) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, IntegrationError> {
    serde_json::from_slice(body).map_err(|error| {
        IntegrationError::Failed(format!("GitHub's answer could not be read: {error}"))
    })
}

fn reset(response: &Response) -> Timestamp {
    response
        .header(RATE_LIMIT_RESET)
        .and_then(|reset| reset.parse::<i64>().ok())
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .unwrap_or_else(|| Timestamp::now() + GRAPHQL_PAUSE)
}

/// The first of `errors` as the error it names, or a reply without data.
fn graphql_error(response: &Response, errors: Vec<GraphQlError>) -> IntegrationError {
    let Some(error) = errors.into_iter().next() else {
        return IntegrationError::Failed(NO_DATA.to_owned());
    };
    match error.kind.as_deref() {
        Some(NOT_FOUND_TYPE) => IntegrationError::NotFound(error.message),
        Some(FORBIDDEN_TYPE) => IntegrationError::Forbidden(error.message),
        Some(RATE_LIMITED_TYPE) => IntegrationError::RateLimited {
            retry_at: reset(response),
        },
        _ => IntegrationError::Failed(error.message),
    }
}
