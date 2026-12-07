//! Requests to one connection's Jira site. Every URL is built under the
//! site's own REST root, so the email and token reach no other server.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::de::DeserializeOwned;

use super::wire::Errors;
use super::{EMAIL_FIELD, TOKEN_FIELD};
use crate::IntegrationError;
use crate::connection::{Connection, Secret};
use crate::integration::ApiAccess;
use crate::transport::{AUTHORIZATION_HEADER, ApiBase, Request};

const REST_ROOT: &str = "rest/api/3";
const ACCEPT: &str = "application/json";
const BASIC: &str = "Basic";
const CREDENTIAL_SEPARATOR: char = ':';
const NO_CREDENTIAL: &str = "The connection holds no email and API token";
const OUTSIDE: &str = "The request leaves the connection's site";

pub(super) struct Api<'a> {
    connection: &'a Connection,
    rest: ApiBase,
    authorization: Secret,
}

impl<'a> Api<'a> {
    pub(super) fn new(connection: &'a Connection) -> Result<Self, IntegrationError> {
        let credential = connection.credential();
        let (Some(email), Some(token)) =
            (credential.field(EMAIL_FIELD), credential.field(TOKEN_FIELD))
        else {
            return Err(IntegrationError::Unauthorized(NO_CREDENTIAL.to_owned()));
        };
        let pair = format!("{}{CREDENTIAL_SEPARATOR}{}", email.expose(), token.expose());
        Ok(Self {
            connection,
            rest: ApiBase::parse(&format!("https://{}/{REST_ROOT}", connection.host()))?,
            authorization: Secret::new(format!("{BASIC} {}", BASE64.encode(pair))),
        })
    }

    pub(super) fn access(self) -> ApiAccess {
        ApiAccess {
            root: self.rest,
            accept: ACCEPT,
            headers: &[],
            credential_header: AUTHORIZATION_HEADER,
            credential: self.authorization,
        }
    }

    pub(super) fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T, IntegrationError> {
        let mut request = Request::get(self.rest.url(segments.iter().copied(), query), ACCEPT);
        if !self.rest.admits(&request.url) {
            return Err(IntegrationError::Invalid(OUTSIDE.to_owned()));
        }
        request.authorization = Some(self.authorization.clone());
        let response = self.connection.send(request)?;
        if !response.is_success() {
            let message = serde_json::from_slice::<Errors>(&response.body)
                .ok()
                .and_then(|errors| {
                    errors
                        .error_messages
                        .into_iter()
                        .chain(errors.errors.into_values())
                        .next()
                })
                .unwrap_or_else(|| format!("Jira answered {}", response.status));
            return Err(IntegrationError::from_status(response.status, message));
        }
        serde_json::from_slice(&response.body).map_err(|error| {
            IntegrationError::Failed(format!("Jira's answer could not be read: {error}"))
        })
    }
}
