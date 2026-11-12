//! Canned answers for browser end-to-end runs, in debug builds only. When
//! [`FIXTURES_VAR`] names a directory, each request is answered from the
//! first of its [`fixture_names`] found there, and from a 404 when none is.
//!
//! A file holds `{"status": 200, "headers": {"etag": "…"}, "body": …}`;
//! `headers` may be left out. A string body is sent as it is, as a raw file's
//! contents are; any other body is sent as JSON. Binary bytes, such as an
//! image, come from a file beside the fixture that `"body_file": "name.png"`
//! names in place of `body`.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::transport::{Request, Response, Transport, TransportError};

pub const FIXTURES_VAR: &str = "CAUDRA_INTEGRATIONS_FIXTURES";
const EXTENSION: &str = ".json";
const SEPARATOR: char = '_';
const QUERY_MARK: char = '?';
const KEPT_PUNCTUATION: [char; 2] = ['.', '-'];
const MAX_SLUG_CHARS: usize = 150;
const SHORTENED_SLUG_CHARS: usize = 100;
const DIGEST_HEX_CHARS: usize = 16;
const OPERATION_FIELD: &str = "operationName";
const VARIABLES_FIELD: &str = "variables";
const VARIABLE_JOIN: char = '-';
const MAX_VARIABLE_CHARS: usize = 64;
const MISSING_STATUS: u16 = 404;
const MESSAGE_FIELD: &str = "message";
const NO_FIXTURE: &str = "No fixture answers this request";
const NOT_BESIDE: &str = "body_file must name a file beside the fixture";

#[derive(Deserialize)]
struct Fixture {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Value,
    body_file: Option<String>,
}

pub struct Fixtures {
    directory: PathBuf,
}

impl Fixtures {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn from_env() -> Option<Self> {
        env::var_os(FIXTURES_VAR)
            .filter(|directory| !directory.is_empty())
            .map(|directory| Self::new(PathBuf::from(directory)))
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The bytes of `file`, which fixture `name` names, read only from the
    /// fixtures' own directory.
    fn beside(&self, name: &str, file: &str) -> Result<Vec<u8>, TransportError> {
        if Path::new(file).file_name() != Some(file.as_ref()) {
            return Err(TransportError::Unreachable(format!("{name}: {NOT_BESIDE}")));
        }
        fs::read(self.directory.join(file))
            .map_err(|error| TransportError::Unreachable(format!("{name}: {file}: {error}")))
    }
}

/// The files that may answer `request`, most specific first. A JSON body
/// naming a GraphQL operation tries `<method>_<slug>_<operationName>_<name>-<value>.json`
/// for each top-level string or number variable of at most 64 characters,
/// by name, then
/// `<method>_<slug>_<operationName>.json`. Every request ends with
/// `<method>_<slug>.json`. The method is lowercase; the slug
/// is the URL's host, port, path and query with every character but ASCII
/// letters, digits, `.` and `-` turned into `_`, so
/// `GET https://api.github.com/repos/o/r/pulls/7/files?per_page=100&page=1`
/// reads `get_api.github.com_repos_o_r_pulls_7_files_per_page_100_page_1.json`.
/// A slug past 150 characters keeps its first 100 and appends `_` and the
/// first 16 hex digits of the whole slug's SHA-256.
pub fn fixture_names(request: &Request) -> Vec<String> {
    let url = &request.url;
    let mut target = url.host_str().unwrap_or_default().to_owned();
    if let Some(port) = url.port() {
        target.push_str(&format!(":{port}"));
    }
    target.push_str(url.path());
    if let Some(query) = url.query() {
        target.push(QUERY_MARK);
        target.push_str(query);
    }
    let base = format!(
        "{}{SEPARATOR}{}",
        request.method.as_str().to_ascii_lowercase(),
        shortened(sanitized(&target))
    );
    let body = request
        .body
        .as_deref()
        .and_then(|body| serde_json::from_slice::<Value>(body).ok());
    let mut names = Vec::new();
    if let Some(body) = &body
        && let Some(operation) = body.get(OPERATION_FIELD).and_then(Value::as_str)
    {
        let mut variables: Vec<(&String, String)> = body
            .get(VARIABLES_FIELD)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| match value {
                Value::String(text) => Some((name, text.clone())),
                Value::Number(number) => Some((name, number.to_string())),
                _ => None,
            })
            .filter(|(_, value)| value.chars().count() <= MAX_VARIABLE_CHARS)
            .collect();
        variables.sort();
        names.extend(variables.into_iter().map(|(name, value)| {
            format!(
                "{base}{SEPARATOR}{operation}{SEPARATOR}{}{EXTENSION}",
                sanitized(&format!("{name}{VARIABLE_JOIN}{value}"))
            )
        }));
        names.push(format!("{base}{SEPARATOR}{operation}{EXTENSION}"));
    }
    names.push(format!("{base}{EXTENSION}"));
    names
}

fn sanitized(text: &str) -> String {
    text.chars()
        .map(|char| {
            if char.is_ascii_alphanumeric() || KEPT_PUNCTUATION.contains(&char) {
                char
            } else {
                SEPARATOR
            }
        })
        .collect()
}

fn shortened(slug: String) -> String {
    if slug.chars().count() <= MAX_SLUG_CHARS {
        return slug;
    }
    let digest: String = Sha256::digest(slug.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let head: String = slug.chars().take(SHORTENED_SLUG_CHARS).collect();
    format!("{head}{SEPARATOR}{}", &digest[..DIGEST_HEX_CHARS])
}

impl Transport for Fixtures {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let names = fixture_names(request);
        for name in &names {
            let data = match fs::read(self.directory.join(name)) {
                Ok(data) => data,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(TransportError::Unreachable(error.to_string())),
            };
            let fixture: Fixture = serde_json::from_slice(&data)
                .map_err(|error| TransportError::Unreachable(format!("{name}: {error}")))?;
            let body = match (fixture.body_file, fixture.body) {
                (Some(file), _) => self.beside(name, &file)?,
                (None, Value::String(text)) => text.into_bytes(),
                (None, body) => serde_json::to_vec(&body)
                    .map_err(|error| TransportError::Unreachable(error.to_string()))?,
            };
            if body.len() > request.max_body {
                return Err(TransportError::TooLarge(request.max_body));
            }
            return Ok(Response {
                status: fixture.status,
                headers: fixture
                    .headers
                    .into_iter()
                    .map(|(name, value)| (name.to_ascii_lowercase(), value))
                    .collect(),
                body,
            });
        }
        tracing::warn!(fixture = ?names, "{NO_FIXTURE}");
        Ok(Response {
            status: MISSING_STATUS,
            headers: Vec::new(),
            body: json!({ MESSAGE_FIELD: format!("{NO_FIXTURE}: {}", names.join(", ")) })
                .to_string()
                .into_bytes(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde::Serialize;
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::*;
    use crate::transport::Method;

    const ACCEPT: &str = "application/json";
    const FILES_URL: &str = "https://api.github.com/repos/o/r/pulls/7/files?per_page=100&page=1";
    const FILES_FIXTURE: &str =
        "get_api.github.com_repos_o_r_pulls_7_files_per_page_100_page_1.json";
    const ENTERPRISE_URL: &str = "https://ghe.example.com:8443/api/v3/user";
    const ENTERPRISE_FIXTURE: &str = "get_ghe.example.com_8443_api_v3_user.json";
    const ENCODED_PROJECT_URL: &str =
        "https://gitlab.example.test/api/v4/projects/octo%2Fhello/merge_requests/7";
    const ENCODED_PROJECT_FIXTURE: &str =
        "get_gitlab.example.test_api_v4_projects_octo_2Fhello_merge_requests_7.json";
    const GRAPHQL_URL: &str = "https://api.github.com/graphql";
    const OPERATION: &str = "ChangeRequestList";
    const OPERATION_FIXTURE: &str = "post_api.github.com_graphql_ChangeRequestList.json";
    const HEAD: &str = "feature/two";
    const NUMBER: u64 = 8;
    const HEAD_FIXTURE: &str =
        "post_api.github.com_graphql_ChangeRequestList_head-feature_two.json";
    const NUMBER_FIXTURE: &str = "post_api.github.com_graphql_ChangeRequestList_number-8.json";
    const GRAPHQL_FIXTURE: &str = "post_api.github.com_graphql.json";
    const RAW_TEXT: &str = "fn main() {}\n";
    const ETAG_VALUE: &str = "\"v1\"";
    const NOT_FOUND: u16 = 404;
    const OK: u16 = 200;
    const BINARY_FILE: &str = "shot.png";
    const BINARY: &[u8] = b"\x89PNG\r\n\x1a\n\x00";

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct GraphQl {
        operation_name: &'static str,
        variables: Value,
    }

    fn get(url: &str) -> Request {
        Request::get(Url::parse(url).unwrap(), ACCEPT)
    }

    fn graphql(variables: Value) -> Request {
        Request::json(
            Method::Post,
            Url::parse(GRAPHQL_URL).unwrap(),
            ACCEPT,
            &GraphQl {
                operation_name: OPERATION,
                variables,
            },
        )
        .unwrap()
    }

    #[test_case(FILES_URL, FILES_FIXTURE; "query")]
    #[test_case(ENTERPRISE_URL, ENTERPRISE_FIXTURE; "port")]
    #[test_case(ENCODED_PROJECT_URL, ENCODED_PROJECT_FIXTURE; "encoded_project_path")]
    fn a_read_names_its_fixture(url: &str, name: &str) {
        assert_eq!(fixture_names(&get(url)), [name]);
    }

    #[test]
    fn a_graphql_operation_names_its_own_fixture_first() {
        assert_eq!(
            fixture_names(&graphql(json!({ "after": null, "states": ["OPEN"] }))),
            [OPERATION_FIXTURE, GRAPHQL_FIXTURE]
        );
    }

    #[test]
    fn graphql_variables_name_fixtures_before_the_operation() {
        assert_eq!(
            fixture_names(&graphql(json!({ "number": NUMBER, "head": HEAD }))),
            [
                HEAD_FIXTURE,
                NUMBER_FIXTURE,
                OPERATION_FIXTURE,
                GRAPHQL_FIXTURE
            ]
        );
    }

    #[test]
    fn a_long_graphql_variable_names_no_fixture() {
        let body = "x".repeat(MAX_VARIABLE_CHARS + 1);
        assert_eq!(
            fixture_names(&graphql(json!({ "body": body }))),
            [OPERATION_FIXTURE, GRAPHQL_FIXTURE]
        );
    }

    #[test]
    fn a_long_slug_is_shortened_with_its_digest() {
        let long = format!("https://api.github.com/{}", "a".repeat(MAX_SLUG_CHARS));

        let names = fixture_names(&get(&long));

        assert!(names[0].len() < MAX_SLUG_CHARS, "{names:?}");
    }

    #[test]
    fn a_fixture_answers_with_its_status_headers_and_raw_body() {
        let directory = TempDir::new().unwrap();
        fs::write(
            directory.path().join(FILES_FIXTURE),
            json!({ "status": OK, "headers": { "ETag": ETAG_VALUE }, "body": RAW_TEXT })
                .to_string(),
        )
        .unwrap();
        let fixtures = Fixtures::new(directory.path().to_path_buf());

        let response = fixtures.send(&get(FILES_URL)).unwrap();

        assert_eq!(response.status, OK);
        assert_eq!(response.header("etag"), Some(ETAG_VALUE));
        assert_eq!(response.body, RAW_TEXT.as_bytes());
    }

    #[test_case(BINARY_FILE, Some(BINARY); "beside_the_fixture")]
    #[test_case("../outside.png", None; "outside_the_directory")]
    fn a_fixture_body_file_is_read_only_beside_it(file: &str, answered: Option<&[u8]>) {
        let directory = TempDir::new().unwrap();
        fs::write(directory.path().join(BINARY_FILE), BINARY).unwrap();
        fs::write(
            directory.path().join(FILES_FIXTURE),
            json!({ "status": OK, "body_file": file }).to_string(),
        )
        .unwrap();
        let fixtures = Fixtures::new(directory.path().to_path_buf());

        let answer = fixtures
            .send(&get(FILES_URL))
            .ok()
            .map(|response| response.body);

        assert_eq!(answer.as_deref(), answered);
    }

    #[test]
    fn a_request_without_a_fixture_is_not_found() {
        let directory = TempDir::new().unwrap();
        let fixtures = Fixtures::new(directory.path().to_path_buf());

        assert_eq!(fixtures.send(&get(FILES_URL)).unwrap().status, NOT_FOUND);
    }
}
