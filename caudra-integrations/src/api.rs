//! Requests an app sends through a connection. The app names a method and a
//! path under the service's REST API root; the URL is built on that root
//! alone, the credential is added here, and the answer comes back with every
//! credential value the app's records must hide.

use std::sync::Arc;

use crate::IntegrationError;
use crate::connection::{Connection, Secret};
use crate::cutoff::Cutoff;
use crate::integration::{ApiAccess, Integration};
use crate::transport::{Method, Request, Response};

const PATH_SEPARATOR: char = '/';
const SCHEME_SEPARATOR: char = ':';
const PERCENT: char = '%';
const BACKSLASH: char = '\\';
const QUERY_MARKS: [char; 2] = ['?', '#'];
const DOT_SEGMENTS: [&str; 2] = [".", ".."];
const SCHEME_GAP: char = ' ';
pub const MAX_PATH_BYTES: usize = 2048;
/// The only headers an app may set: content negotiation, conditional requests, the API version
/// GitHub lets a caller pick, and the token Jira asks for on uploads. Any other header could
/// carry a credential, name another user, override the method or steer a proxy.
const SETTABLE_HEADERS: [&str; 8] = [
    "accept",
    "content-type",
    "if-match",
    "if-none-match",
    "if-modified-since",
    "if-unmodified-since",
    "x-github-api-version",
    "x-atlassian-token",
];
/// Query parameters that make a service act as another user or with another method.
const RESERVED_QUERY: [&str; 2] = ["sudo", "_method"];

pub const PATH_TOO_LONG: &str = "the path is longer than 2048 bytes";
pub const PATH_URL: &str =
    "the path must lie under the connection's API root, not name a URL or a scheme";
pub const PATH_EMPTY_SEGMENT: &str = "the path may not start with // or hold an empty segment";
pub const PATH_DOT_SEGMENT: &str = "the path may not hold a . or .. segment";
pub const PATH_ENCODED: &str =
    "write the path unencoded, without %: each segment is percent-encoded when it is sent";
pub const PATH_QUERY: &str = "put query parameters in query, not in the path";
pub const PATH_CHARACTER: &str = "the path may not hold a backslash or a control character";
pub const UNSETTABLE_HEADER: &str = "is not a header an app may set; it may set";
pub const RESERVED_QUERY_PARAMETER: &str =
    "is a query parameter that changes who acts or which method runs, so an app may not send it";
const OUTSIDE: &str = "The request leaves the connection's API";

/// A request an app sends through a connection, already checked against its
/// grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRequest {
    pub method: Method,
    /// Relative to the API root, unencoded, with at most one leading `/`.
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub max_body: usize,
}

/// The connection an app's call goes through, the user the app's binding expects it to sign in
/// as, the cutoff past which it sends nothing, and whether it follows redirects.
pub struct AppTarget {
    pub connection: String,
    pub identity: String,
    pub cutoff: Arc<Cutoff>,
    pub follows_redirects: bool,
}

/// What a call through a connection came to, with every credential value it
/// carried, so the caller hides them in whatever it shows.
pub struct Sent<T> {
    pub answer: Result<T, IntegrationError>,
    pub hidden: Vec<Secret>,
}

/// The segments of `path` under an API root, or why it could leave the root.
pub fn path_segments(path: &str) -> Result<Vec<&str>, &'static str> {
    if path.len() > MAX_PATH_BYTES {
        return Err(PATH_TOO_LONG);
    }
    if path
        .chars()
        .any(|char| char == BACKSLASH || char.is_control())
    {
        return Err(PATH_CHARACTER);
    }
    if path.contains(QUERY_MARKS) {
        return Err(PATH_QUERY);
    }
    if path.contains(PERCENT) {
        return Err(PATH_ENCODED);
    }
    let relative = path.strip_prefix(PATH_SEPARATOR).unwrap_or(path);
    if relative.is_empty() {
        return Ok(Vec::new());
    }
    let segments: Vec<&str> = relative.split(PATH_SEPARATOR).collect();
    if segments[0].contains(SCHEME_SEPARATOR) {
        return Err(PATH_URL);
    }
    if segments.iter().any(|segment| segment.is_empty()) {
        return Err(PATH_EMPTY_SEGMENT);
    }
    if segments
        .iter()
        .any(|segment| DOT_SEGMENTS.contains(&segment.trim()))
    {
        return Err(PATH_DOT_SEGMENT);
    }
    Ok(segments)
}

/// Why an app may not send a request with the headers and query parameters these names give,
/// if it may not.
pub fn check_names<'a>(
    headers: impl IntoIterator<Item = &'a str>,
    query: impl IntoIterator<Item = &'a str>,
) -> Result<(), String> {
    if let Some(name) = headers.into_iter().find(|name| {
        !SETTABLE_HEADERS
            .iter()
            .any(|settable| name.eq_ignore_ascii_case(settable))
    }) {
        return Err(format!(
            "{name} {UNSETTABLE_HEADER} {}",
            SETTABLE_HEADERS.join(", ")
        ));
    }
    match query.into_iter().find(|name| {
        RESERVED_QUERY
            .iter()
            .any(|reserved| name.trim().eq_ignore_ascii_case(reserved))
    }) {
        Some(name) => Err(format!("{name} {RESERVED_QUERY_PARAMETER}")),
        None => Ok(()),
    }
}

/// Sends `request` on `access`'s API root with its credential, refusing a redirect that leaves
/// the root. It never uses kept answers; any method but GET and HEAD drops them, so other
/// callers of the connection read what the service holds now.
pub(crate) fn send(
    connection: &Connection,
    access: ApiAccess,
    request: ApiRequest,
) -> Result<Response, IntegrationError> {
    let segments = path_segments(&request.path)
        .map_err(|reason| IntegrationError::Invalid(reason.to_owned()))?;
    check_names(
        request.headers.iter().map(|(name, _)| name.as_str()),
        request.query.iter().map(|(name, _)| name.as_str()),
    )
    .map_err(IntegrationError::Invalid)?;
    let query: Vec<(&str, &str)> = request
        .query
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let url = access.root.url(segments, &query);
    if !access.root.admits(&url) {
        return Err(IntegrationError::Invalid(OUTSIDE.to_owned()));
    }
    let outbound = Request {
        method: request.method,
        headers: access.headers,
        authorization: Some(access.credential),
        credential_header: access.credential_header,
        body: request.body,
        max_body: request.max_body,
        cacheable: false,
        extra: request.headers,
        ..Request::get(url, access.accept)
    };
    let answer = connection.send_under(outbound, &access.root);
    if !matches!(request.method, Method::Get | Method::Head) {
        connection.forget_answers();
    }
    answer
}

/// Every credential value of `connection` an answer could echo: the secret
/// fields `service` asks for, and the header value it sends with the token
/// after its scheme.
pub(crate) fn hidden(service: &dyn Integration, connection: &Connection) -> Vec<Secret> {
    let plain = |field: &str| {
        service
            .descriptor()
            .fields
            .iter()
            .any(|known| known.id == field && !known.secret)
    };
    let mut hidden: Vec<Secret> = connection
        .credential()
        .fields()
        .filter(|(field, _)| !plain(field))
        .map(|(_, value)| value.clone())
        .collect();
    if let Ok(access) = service.authorize(connection) {
        if let Some((_, token)) = access.credential.expose().split_once(SCHEME_GAP) {
            hidden.push(Secret::new(token.to_owned()));
        }
        hidden.push(access.credential);
    }
    hidden
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use serde_json::json;
    use test_case::test_case;
    use url::Url;

    use super::*;
    use crate::connection::{Credential, Host, NOT_FOLLOWED, RequestPolicy};
    use crate::testing::{Fake, TOKEN, connection, http};
    use crate::transport::{AUTHORIZATION_HEADER, ApiBase, MAX_JSON_BYTES};

    const HOST: &str = "code.example";
    const ROOT: &str = "https://code.example/api/v1";
    const JSON: &str = "application/json";
    const BEARER: &str = "Bearer";
    const CONNECTION: &str = "conn";
    const USER_URL: &str = "https://code.example/api/v1/user";
    const SUDO_QUERY: &str = "SUDO";
    const FAR: Duration = Duration::from_secs(60);
    const METHOD_QUERY: &str = "_method";

    fn access() -> ApiAccess {
        ApiAccess {
            root: ApiBase::parse(ROOT).unwrap(),
            accept: JSON,
            headers: &[],
            credential_header: AUTHORIZATION_HEADER,
            credential: Secret::new(format!("{BEARER} {TOKEN}")),
        }
    }

    fn request(method: Method, path: &str) -> ApiRequest {
        ApiRequest {
            method,
            path: path.to_owned(),
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
            max_body: MAX_JSON_BYTES,
        }
    }

    #[test_case("https://evil.example/x", PATH_URL; "absolute_url")]
    #[test_case("//evil.example/x", PATH_EMPTY_SEGMENT; "network_path")]
    #[test_case("javascript:alert", PATH_URL; "scheme")]
    #[test_case("repos/../../evil", PATH_DOT_SEGMENT; "dot_dot")]
    #[test_case("repos/./x", PATH_DOT_SEGMENT; "dot")]
    #[test_case("repos/%2e%2e/evil", PATH_ENCODED; "encoded_dot_dot")]
    #[test_case("repos/a%2fb", PATH_ENCODED; "encoded_separator")]
    #[test_case("repos/x?admin=1", PATH_QUERY; "query")]
    #[test_case("repos/x#top", PATH_QUERY; "fragment")]
    #[test_case("repos\\..\\evil", PATH_CHARACTER; "backslash")]
    #[test_case("repos/a\nb", PATH_CHARACTER; "control")]
    #[test_case("repos//x", PATH_EMPTY_SEGMENT; "empty_segment")]
    fn a_path_that_could_leave_the_root_is_refused_before_sending(path: &str, reason: &str) {
        let fake = Arc::new(Fake::default());

        let refused = send(
            &connection(&fake, HOST),
            access(),
            request(Method::Get, path),
        );

        assert_eq!(refused, Err(IntegrationError::Invalid(reason.to_owned())));
        assert!(fake.sent().is_empty());
    }

    #[test_case("/issue/PROJ-1", "https://code.example/api/v1/issue/PROJ-1"; "leading_slash")]
    #[test_case("repos/o/r/contents/a b.md", "https://code.example/api/v1/repos/o/r/contents/a%20b.md"; "encoded_segment")]
    #[test_case("", "https://code.example/api/v1"; "the_root")]
    fn a_path_joins_the_api_root(path: &str, url: &str) {
        let fake = Arc::new(Fake::default());
        fake.json(url, &json!({}));

        let answer = send(
            &connection(&fake, HOST),
            access(),
            request(Method::Get, path),
        )
        .unwrap();

        assert_eq!(answer.status, 200);
        let sent = fake.sent();
        assert_eq!(sent[0].url, url);
        assert_eq!(
            sent[0].authorization.as_deref(),
            Some(format!("{BEARER} {TOKEN}").as_str())
        );
    }

    #[test_case("Authorization", &[]; "the_credential_header")]
    #[test_case("cookie", &[]; "a_cookie")]
    #[test_case("Host", &[]; "the_host")]
    #[test_case("X-HTTP-Method-Override", &[]; "a_method_override")]
    #[test_case("Sudo", &[]; "sudo")]
    #[test_case("X-Original-URL", &[]; "an_original_url")]
    #[test_case("Forwarded", &[]; "forwarded")]
    #[test_case("accept", &[(SUDO_QUERY, "root")]; "a_sudo_query_parameter")]
    #[test_case("accept", &[(METHOD_QUERY, "DELETE")]; "a_method_query_parameter")]
    fn a_header_or_query_parameter_an_app_may_not_set_is_refused(
        header: &str,
        query: &[(&str, &str)],
    ) {
        let fake = Arc::new(Fake::default());
        let mut request = request(Method::Post, "user");
        request.headers.push((header.to_owned(), "x".to_owned()));
        request.query.extend(
            query
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );

        let refused = send(&connection(&fake, HOST), access(), request);

        assert!(matches!(refused, Err(IntegrationError::Invalid(_))));
        assert!(fake.sent().is_empty());
    }

    #[test_case("https://evil.example/collect"; "another_host")]
    #[test_case("/admin/users"; "the_same_host_outside_the_api_root")]
    fn a_redirect_out_of_the_api_root_is_never_followed(location: &str) {
        let fake = Arc::new(Fake::default());
        fake.reply(USER_URL, 302, &[("location", location)], Vec::new());

        let refused = send(
            &connection(&fake, HOST),
            access(),
            request(Method::Get, "user"),
        );

        assert!(matches!(refused, Err(IntegrationError::Failed(_))));
        assert!(
            fake.sent().iter().all(|sent| sent.url.starts_with(ROOT)),
            "{:?}",
            fake.sent()
        );
    }

    #[test]
    fn a_redirect_is_not_followed_where_it_may_leave_the_repository() {
        let fake = Arc::new(Fake::default());
        let moved = format!("{ROOT}/repositories/1");
        fake.reply(USER_URL, 301, &[("location", &moved)], Vec::new());
        fake.json(&moved, &json!({}));
        let answer = |follows_redirects| {
            let cutoff = Arc::new(Cutoff::new(Instant::now() + FAR));
            let connection = connection(&fake, HOST).for_app(cutoff, follows_redirects);
            send(&connection, access(), request(Method::Get, "user"))
        };

        let refused = Err(IntegrationError::Failed(NOT_FOLLOWED.to_owned()));
        assert_eq!(answer(false), refused);
        assert_eq!(fake.sent().len(), 1);
        assert_eq!(answer(true).unwrap().status, 200);
    }

    #[test]
    fn every_app_read_reaches_the_service() {
        let fake = Arc::new(Fake::default());
        fake.json(USER_URL, &json!({}));
        let connection = kept_connection(&fake);

        send(&connection, access(), request(Method::Get, "user")).unwrap();
        send(&connection, access(), request(Method::Get, "user")).unwrap();

        assert_eq!(fake.sent().len(), 2);
    }

    #[test]
    fn an_app_write_drops_what_other_callers_kept() {
        let fake = Arc::new(Fake::default());
        fake.json(USER_URL, &json!({}));
        let connection = kept_connection(&fake);
        let read = || Request::get(Url::parse(USER_URL).unwrap(), JSON);
        connection.send(read()).unwrap();
        connection.send(read()).unwrap();
        let kept = fake.sent().len();

        send(&connection, access(), request(Method::Post, "user")).unwrap();
        connection.send(read()).unwrap();

        assert_eq!(kept, 1);
        assert_eq!(fake.sent().len(), 3);
    }

    fn kept_connection(fake: &Arc<Fake>) -> Connection {
        Connection::new(
            CONNECTION.to_owned(),
            Host::parse(HOST).unwrap(),
            Credential::default(),
            http(fake),
            RequestPolicy::DEFAULT,
        )
    }
}
