//! Requests to one connection's GitLab API. The REST and GraphQL roots come
//! from the connection's own host and nowhere else, and every URL is built
//! under them, so the token reaches no other server.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use super::wire::{GraphQlReply, User};
use super::{OAUTH_FIELD, TOKEN_FIELD};
use crate::IntegrationError;
use crate::connection::{Connection, Secret};
use crate::integration::ApiAccess;
use crate::media::MediaCredential;
use crate::transport::{AUTHORIZATION_HEADER, ApiBase, Method, Request, Response};

const REST_ROOT: &str = "api/v4";
const GRAPHQL_ROOT: &str = "api/graphql";
const JSON_ACCEPT: &str = "application/json";
const RAW_ACCEPT: &str = "*/*";
const PRIVATE_TOKEN_HEADER: &str = "private-token";
const BEARER: &str = "Bearer";
const USER: &str = "user";
const MESSAGE_FIELD: &str = "message";
const ERROR_FIELD: &str = "error";
const ERROR_DESCRIPTION_FIELD: &str = "error_description";
const NO_TOKEN: &str = "The connection holds no token";
const OUTSIDE: &str = "The request leaves the connection's API";
const NO_DATA: &str = "GitLab answered without data";

/// What a raw file read answered.
pub(super) enum Raw {
    Content(Vec<u8>),
    Missing,
    TooLarge,
}

/// A GraphQL query and the operation name it declares.
pub(super) struct Document {
    pub operation: &'static str,
    pub text: &'static str,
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
    credential: Secret,
    credential_header: &'static str,
}

impl<'a> Api<'a> {
    /// A pasted token goes in `PRIVATE-TOKEN`. An OAuth token from the glab
    /// login goes as a bearer token.
    pub(super) fn new(connection: &'a Connection) -> Result<Self, IntegrationError> {
        let credential = connection.credential();
        let token = credential
            .field(TOKEN_FIELD)
            .ok_or_else(|| IntegrationError::Unauthorized(NO_TOKEN.to_owned()))?;
        let (credential_header, credential) = match credential.field(OAUTH_FIELD) {
            Some(_) => (
                AUTHORIZATION_HEADER,
                Secret::new(format!("{BEARER} {}", token.expose())),
            ),
            None => (PRIVATE_TOKEN_HEADER, token.clone()),
        };
        let host = connection.host();
        Ok(Self {
            connection,
            rest: ApiBase::parse(&format!("https://{host}/{REST_ROOT}"))?,
            graphql: ApiBase::parse(&format!("https://{host}/{GRAPHQL_ROOT}"))?,
            credential,
            credential_header,
        })
    }

    pub(super) fn access(self) -> ApiAccess {
        ApiAccess {
            root: self.rest,
            accept: JSON_ACCEPT,
            headers: &[],
            credential_header: self.credential_header,
            credential: self.credential,
        }
    }

    pub(super) fn connection(&self) -> &Connection {
        self.connection
    }

    pub(super) fn url(&self, segments: &[&str], query: &[(&str, &str)]) -> Url {
        self.rest.url(segments.iter().copied(), query)
    }

    /// Whether `url` lies under this connection's REST root.
    pub(super) fn admits(&self, url: &Url) -> bool {
        self.rest.admits(url)
    }

    /// The credential as a media request under the REST root carries it.
    pub(super) fn media_credential(&self) -> MediaCredential {
        MediaCredential {
            header: self.credential_header,
            value: self.credential.clone(),
        }
    }

    pub(super) fn viewer(&self) -> Result<User, IntegrationError> {
        self.get(&[USER], &[])
    }

    pub(super) fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T, IntegrationError> {
        decode(
            &self
                .send(Request::get(self.url(segments, query), JSON_ACCEPT))?
                .body,
        )
    }

    /// A read that skips kept answers, for the head a branch action checks.
    pub(super) fn get_fresh<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T, IntegrationError> {
        let mut request = Request::get(self.url(segments, query), JSON_ACCEPT);
        request.cacheable = false;
        decode(&self.send(request)?.body)
    }

    /// A file's bytes, read no further than `max_bytes`.
    pub(super) fn raw(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<Raw, IntegrationError> {
        let mut request = Request::get(self.url(segments, query), RAW_ACCEPT);
        request.max_body = max_bytes;
        match self.send(request) {
            Ok(response) => Ok(Raw::Content(response.body)),
            Err(IntegrationError::NotFound(_)) => Ok(Raw::Missing),
            Err(IntegrationError::TooLarge(_)) => Ok(Raw::TooLarge),
            Err(error) => Err(error),
        }
    }

    /// The headers GitLab answers a `HEAD` of a REST path with.
    pub(super) fn head(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Response, IntegrationError> {
        let mut request = Request::get(self.url(segments, query), JSON_ACCEPT);
        request.method = Method::Head;
        request.cacheable = false;
        self.send(request)
    }

    /// Sends `body` to a REST path and decodes the answer.
    pub(super) fn send_json<T: DeserializeOwned>(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<T, IntegrationError> {
        let request = Request::json(method, self.url(segments, &[]), JSON_ACCEPT, body)?;
        decode(&self.send(request)?.body)
    }

    /// Sends `body` to a REST path and answers whatever status came back, for
    /// a write that tells some refusals apart itself.
    pub(super) fn write(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<Response, IntegrationError> {
        let request = Request::json(method, self.url(segments, &[]), JSON_ACCEPT, body)?;
        self.exchange(request)
    }

    pub(super) fn delete(&self, segments: &[&str]) -> Result<Response, IntegrationError> {
        let mut request = Request::get(self.url(segments, &[]), JSON_ACCEPT);
        request.method = Method::Delete;
        request.cacheable = false;
        self.exchange(request)
    }

    /// Runs a query, kept and revalidated like a REST read since it changes
    /// nothing.
    pub(super) fn query<T: DeserializeOwned, V: Serialize>(
        &self,
        document: &Document,
        variables: &V,
    ) -> Result<T, IntegrationError> {
        let mut request = Request::json(
            Method::Post,
            self.graphql.root().clone(),
            JSON_ACCEPT,
            &GraphQlRequest {
                query: document.text,
                operation_name: document.operation,
                variables,
            },
        )?;
        request.cacheable = true;
        let reply: GraphQlReply<T> = decode(&self.send(request)?.body)?;
        if let Some(error) = reply.errors.into_iter().next() {
            return Err(IntegrationError::Failed(error.message));
        }
        reply
            .data
            .ok_or_else(|| IntegrationError::Failed(NO_DATA.to_owned()))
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
        request.authorization = Some(self.credential.clone());
        request.credential_header = self.credential_header;
        self.connection.send(request)
    }
}

/// GitLab's own words for a refusal: its `message` as a sentence, a list,
/// or fields with their reasons, else its OAuth `error`, else its status.
pub(super) fn refusal_message(response: &Response) -> String {
    let body = serde_json::from_slice::<Value>(&response.body).unwrap_or_default();
    let message = match body.get(MESSAGE_FIELD) {
        Some(Value::String(message)) => Some(message.clone()),
        Some(Value::Array(reasons)) => reasons.iter().find_map(Value::as_str).map(str::to_owned),
        Some(Value::Object(fields)) => fields.iter().find_map(|(field, reasons)| {
            let reason = match reasons {
                Value::Array(reasons) => reasons.iter().find_map(Value::as_str),
                reason => reason.as_str(),
            }?;
            Some(format!("{field} {reason}"))
        }),
        _ => None,
    };
    message
        .or_else(|| {
            [ERROR_DESCRIPTION_FIELD, ERROR_FIELD]
                .into_iter()
                .find_map(|field| body.get(field)?.as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| format!("GitLab answered {}", response.status))
}

pub(super) fn refusal(response: &Response) -> IntegrationError {
    IntegrationError::from_status(response.status, refusal_message(response))
}

pub(super) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, IntegrationError> {
    serde_json::from_slice(body).map_err(|error| {
        IntegrationError::Failed(format!("GitLab's answer could not be read: {error}"))
    })
}
