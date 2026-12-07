//! Requests to one connection's Gitea or Forgejo API. Every URL is built
//! under `https://{host}/api/v1`, or the Forgejo-only root beside it, so the
//! token reaches no other server.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use super::TOKEN_FIELD;
use super::wire::{User, VersionReply};
use crate::IntegrationError;
use crate::connection::{Connection, Secret};
use crate::integration::ApiAccess;
use crate::media::MediaCredential;
use crate::model::RepoRef;
use crate::transport::{AUTHORIZATION_HEADER, ApiBase, Method, Request, Response};

const REST_ROOT: &str = "api/v1";
const FORGEJO_ROOT: &str = "api/forgejo/v1";
const JSON_ACCEPT: &str = "application/json";
const RAW_ACCEPT: &str = "*/*";
const TOKEN_SCHEME: &str = "token";
pub(super) const REPOS: &str = "repos";
pub(super) const USER: &str = "user";
const VERSION: &str = "version";
const MESSAGE_FIELD: &str = "message";
const TOTAL_COUNT_HEADER: &str = "x-total-count";
const LINK_HEADER: &str = "link";
const NEXT_RELATION: &str = "rel=\"next\"";
const LIMIT: &str = "limit";
const PAGE: &str = "page";
/// The most items both products answer a page with unless an
/// administrator changes it.
pub(super) const PAGE_SIZE: usize = 50;
pub(super) const MAX_PAGES: usize = 10;
pub(super) const FIRST_PAGE: usize = 1;
const UNAUTHORIZED: u16 = 401;
const FORBIDDEN: u16 = 403;
const NOT_FOUND: u16 = 404;
const NOT_ALLOWED: u16 = 405;
const UNPROCESSABLE: u16 = 422;
const SERVER_ERRORS: u16 = 500;
const PATH_SEPARATOR: char = '/';
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
const NO_TOKEN: &str = "The connection holds no token";
const OUTSIDE: &str = "The request leaves the connection's API";
const NOT_OWNER_AND_NAME: &str = "Repo must be an owner and a name such as owner/name";
const INVALID_PATH: &str = "Path must name a file inside the repository";
const INVALID_CURSOR: &str = "The cursor is not one this list gave";

/// A write that carries nothing.
#[derive(Serialize)]
pub(super) struct Empty {}

/// What a raw file read answered.
pub(super) enum Raw {
    Content(Vec<u8>),
    Missing,
    TooLarge,
}

/// One page of a list and what the server said about the rest.
pub(super) struct Paged<T> {
    pub items: Vec<T>,
    size: usize,
    total: Option<usize>,
    /// Whether the `Link` header names a next page, when it was sent.
    next: Option<bool>,
}

impl<T> Paged<T> {
    /// Whether a page follows this one, `seen` counting every item listed
    /// up to here. An administrator may cap a page below the size asked
    /// for, so the server's own count wins over a short page.
    pub fn more(&self, seen: usize) -> bool {
        if self.items.is_empty() {
            return false;
        }
        match (self.next, self.total) {
            (Some(next), _) => next,
            (None, Some(total)) => seen < total,
            (None, None) => self.items.len() >= self.size,
        }
    }
}

pub(super) struct Api<'a> {
    connection: &'a Connection,
    rest: ApiBase,
    forgejo: ApiBase,
    credential: Secret,
}

impl<'a> Api<'a> {
    pub(super) fn new(connection: &'a Connection) -> Result<Self, IntegrationError> {
        let token = connection
            .credential()
            .field(TOKEN_FIELD)
            .ok_or_else(|| IntegrationError::Unauthorized(NO_TOKEN.to_owned()))?;
        let host = connection.host();
        Ok(Self {
            connection,
            rest: ApiBase::parse(&format!("https://{host}/{REST_ROOT}"))?,
            forgejo: ApiBase::parse(&format!("https://{host}/{FORGEJO_ROOT}"))?,
            credential: Secret::new(format!("{TOKEN_SCHEME} {}", token.expose())),
        })
    }

    pub(super) fn access(self) -> ApiAccess {
        ApiAccess {
            root: self.rest,
            accept: JSON_ACCEPT,
            headers: &[],
            credential_header: AUTHORIZATION_HEADER,
            credential: self.credential,
        }
    }

    pub(super) fn connection(&self) -> &Connection {
        self.connection
    }

    pub(super) fn viewer(&self) -> Result<User, IntegrationError> {
        self.get(&[USER], &[])
    }

    /// What `/api/v1/version` answers, `None` when it is not a version.
    pub(super) fn version(&self) -> Result<Option<VersionReply>, IntegrationError> {
        self.version_at(self.rest.url([VERSION], &[]))
    }

    /// What Forgejo's own version route answers, `None` where it is missing
    /// as on Gitea.
    pub(super) fn forgejo_version(&self) -> Result<Option<VersionReply>, IntegrationError> {
        self.version_at(self.forgejo.url([VERSION], &[]))
    }

    fn version_at(&self, url: Url) -> Result<Option<VersionReply>, IntegrationError> {
        let response = self.exchange(Request::get(url, JSON_ACCEPT))?;
        match response.status {
            _ if response.is_success() => Ok(serde_json::from_slice(&response.body).ok()),
            UNAUTHORIZED | FORBIDDEN => Err(self.refusal(&response)),
            status if status >= SERVER_ERRORS => Err(self.refusal(&response)),
            _ => Ok(None),
        }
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

    /// A read that skips kept answers, for the state a write checks first.
    pub(super) fn get_fresh<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T, IntegrationError> {
        let mut request = Request::get(self.url(segments, query), JSON_ACCEPT);
        request.cacheable = false;
        decode(&self.send(request)?.body)
    }

    /// A read that skips kept answers and answers whatever status came
    /// back, for a read that tells some answers apart itself.
    pub(super) fn get_answer(&self, segments: &[&str]) -> Result<Response, IntegrationError> {
        let mut request = Request::get(self.url(segments, &[]), JSON_ACCEPT);
        request.cacheable = false;
        self.exchange(request)
    }

    /// Page `page` of a list, `size` items long at most.
    pub(super) fn page<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        page: usize,
        size: usize,
    ) -> Result<Paged<T>, IntegrationError> {
        let page = page.to_string();
        let limit = size.to_string();
        let paged = [query, &[(LIMIT, limit.as_str()), (PAGE, page.as_str())]].concat();
        let response = self.send(Request::get(self.url(segments, &paged), JSON_ACCEPT))?;
        Ok(Paged {
            items: decode(&response.body)?,
            size,
            total: response
                .header(TOTAL_COUNT_HEADER)
                .and_then(|total| total.trim().parse().ok()),
            next: response
                .header(LINK_HEADER)
                .map(|link| link.contains(NEXT_RELATION)),
        })
    }

    /// Every page of a list up to `max_pages`, and whether more were left.
    pub(super) fn pages<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        max_pages: usize,
    ) -> Result<(Vec<T>, bool), IntegrationError> {
        let mut items = Vec::new();
        for page in FIRST_PAGE..=max_pages {
            let found = self.page::<T>(segments, query, page, PAGE_SIZE)?;
            let more = found.more(items.len() + found.items.len());
            items.extend(found.items);
            if !more {
                return Ok((items, false));
            }
        }
        Ok((items, true))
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

    /// Sends `body` to a path and decodes the answer.
    pub(super) fn send_json<T: DeserializeOwned>(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<T, IntegrationError> {
        let request = Request::json(method, self.url(segments, &[]), JSON_ACCEPT, body)?;
        decode(&self.send(request)?.body)
    }

    /// Sends `body` to a path and answers whatever status came back, for a
    /// write that tells some refusals apart itself.
    pub(super) fn write(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<Response, IntegrationError> {
        self.write_with(method, segments, &[], body)
    }

    /// [`Api::write`] to a path with a query.
    pub(super) fn write_with(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: &impl Serialize,
    ) -> Result<Response, IntegrationError> {
        let request = Request::json(method, self.url(segments, query), JSON_ACCEPT, body)?;
        self.exchange(request)
    }

    /// A write whose answer only has to be a success.
    pub(super) fn send_ok(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<(), IntegrationError> {
        let response = self.write(method, segments, body)?;
        if response.is_success() {
            Ok(())
        } else {
            Err(self.refusal(&response))
        }
    }

    /// The token as a media request on the connection's host carries it.
    pub(super) fn media_credential(&self) -> MediaCredential {
        MediaCredential {
            header: AUTHORIZATION_HEADER,
            value: self.credential.clone(),
        }
    }

    /// A write to a route only some versions have: a 404 or 405 says this
    /// server lacks it.
    pub(super) fn gated<T: DeserializeOwned>(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
        missing: &str,
    ) -> Result<Option<T>, IntegrationError> {
        let response = self.write(method, segments, body)?;
        match response.status {
            NOT_FOUND | NOT_ALLOWED => Err(IntegrationError::Unsupported(missing.to_owned())),
            _ if !response.is_success() => Err(self.refusal(&response)),
            _ if response.body.is_empty() => Ok(None),
            _ => decode(&response.body).map(Some),
        }
    }

    /// The refusal a status other than success stands for. A refused token
    /// never repeats the server's words, which can quote the token.
    pub(super) fn refusal(&self, response: &Response) -> IntegrationError {
        let host = self.connection.host();
        let message = message(response);
        match response.status {
            UNAUTHORIZED => {
                IntegrationError::Unauthorized(format!("{host} refused the access token"))
            }
            FORBIDDEN => IntegrationError::Forbidden(
                message.unwrap_or_else(|| format!("{host} refused the request")),
            ),
            UNPROCESSABLE => IntegrationError::Invalid(
                message.unwrap_or_else(|| format!("{host} refused the request as invalid")),
            ),
            status => IntegrationError::from_status(
                status,
                message.unwrap_or_else(|| format!("{host} answered {status}")),
            ),
        }
    }

    pub(super) fn url(&self, segments: &[&str], query: &[(&str, &str)]) -> Url {
        self.rest.url(segments.iter().copied(), query)
    }

    fn send(&self, request: Request) -> Result<Response, IntegrationError> {
        let response = self.exchange(request)?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(self.refusal(&response))
        }
    }

    fn exchange(&self, mut request: Request) -> Result<Response, IntegrationError> {
        if !self.rest.admits(&request.url) && !self.forgejo.admits(&request.url) {
            return Err(IntegrationError::Invalid(OUTSIDE.to_owned()));
        }
        request.authorization = Some(self.credential.clone());
        request.credential_header = AUTHORIZATION_HEADER;
        self.connection.send(request)
    }
}

/// The server's own `message`, when it sent one.
pub(super) fn message(response: &Response) -> Option<String> {
    serde_json::from_slice::<Value>(&response.body)
        .ok()?
        .get(MESSAGE_FIELD)?
        .as_str()
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(str::to_owned)
}

pub(super) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, IntegrationError> {
    serde_json::from_slice(body).map_err(|error| {
        IntegrationError::Failed(format!("The server's answer could not be read: {error}"))
    })
}

/// The segments that name `repo` under the API root, followed by `rest`.
/// Both products name a repository by its owner and name alone.
pub(super) fn repo_path<'a>(
    repo: &'a RepoRef,
    rest: &[&'a str],
) -> Result<Vec<&'a str>, IntegrationError> {
    let mut segments = repo.segments();
    match (segments.next(), segments.next(), segments.next()) {
        (Some(owner), Some(name), None) => Ok([&[REPOS, owner, name], rest].concat()),
        _ => Err(IntegrationError::Invalid(NOT_OWNER_AND_NAME.to_owned())),
    }
}

/// The components of a file's path, refused unless it names a file inside
/// the repository.
pub(super) fn path_segments(path: &str) -> Result<Vec<&str>, IntegrationError> {
    let segments: Vec<&str> = path.split(PATH_SEPARATOR).collect();
    let valid = segments.iter().all(|segment| {
        !segment.is_empty() && *segment != CURRENT_DIRECTORY && *segment != PARENT_DIRECTORY
    });
    if valid {
        Ok(segments)
    } else {
        Err(IntegrationError::Invalid(INVALID_PATH.to_owned()))
    }
}

pub(super) fn cursor_page(cursor: Option<&str>) -> Result<usize, IntegrationError> {
    match cursor {
        Some(cursor) => cursor
            .parse::<usize>()
            .ok()
            .filter(|page| *page >= FIRST_PAGE)
            .ok_or_else(|| IntegrationError::Invalid(INVALID_CURSOR.to_owned())),
        None => Ok(FIRST_PAGE),
    }
}
