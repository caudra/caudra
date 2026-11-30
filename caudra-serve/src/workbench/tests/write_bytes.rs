use std::fs;

use caudra_files::fs::confined::MAX_FILE_BYTES;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;
use url::form_urlencoded;

use super::super::files::hash;
use super::{AFTER_NUL, BINARY, FILE, Fixture, NESTED_DIR, NESTED_NEW_FILE, ORIGINAL};
use crate::test_server::Reply;

const WRITE_BYTES: &str = "write-bytes";
const OUTSIDE: &str = "../outside.bin";
const STALE_HASH: &str = "stale";

pub(super) fn write_bytes(
    fixture: &Fixture,
    path: &str,
    expected_hash: Option<&str>,
    body: Vec<u8>,
) -> Reply {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("path", path);
    if let Some(expected) = expected_hash {
        query.append_pair("expected_hash", expected);
    }
    let url = fixture.url(&format!("{WRITE_BYTES}?{}", query.finish()));
    fixture.server.send(Method::PUT, &url, |request| {
        request.bearer_auth(&fixture.token).body(body)
    })
}

#[test]
fn bytes_without_a_hash_make_a_new_file_and_its_folders() {
    let fixture = Fixture::new();
    let reply = write_bytes(&fixture, NESTED_NEW_FILE, None, BINARY.to_vec());
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        json!({"hash": hash(BINARY)})
    );
    assert_eq!(
        fs::read(fixture.root.path().join(NESTED_NEW_FILE)).unwrap(),
        BINARY
    );
}

#[test_case(ORIGINAL.as_bytes(), BINARY; "text")]
#[test_case(BINARY, AFTER_NUL; "binary")]
fn bytes_with_the_current_hash_replace_the_file(before: &[u8], after: &[u8]) {
    let fixture = Fixture::new();
    let path = fixture.root.path().join(FILE);
    fs::write(&path, before).unwrap();
    let reply = write_bytes(&fixture, FILE, Some(&hash(before)), after.to_vec());
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(fs::read(&path).unwrap(), after);
}

#[test_case(FILE, None, StatusCode::CONFLICT; "existing_file_without_a_hash")]
#[test_case(FILE, Some(STALE_HASH), StatusCode::PRECONDITION_FAILED; "stale_hash")]
#[test_case(NESTED_DIR, None, StatusCode::CONFLICT; "folder")]
#[test_case(OUTSIDE, None, StatusCode::FORBIDDEN; "outside_the_worktree")]
#[test_case("", None, StatusCode::BAD_REQUEST; "empty_path")]
fn refused_bytes_leave_the_worktree_as_it_was(
    path: &str,
    expected: Option<&str>,
    status: StatusCode,
) {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root.path().join(NESTED_DIR)).unwrap();
    let reply = write_bytes(&fixture, path, expected, BINARY.to_vec());
    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        ORIGINAL
    );
    assert!(fixture.root.path().join(NESTED_DIR).is_dir());
    assert!(
        !fixture
            .root
            .path()
            .parent()
            .unwrap()
            .join("outside.bin")
            .exists()
    );
}

#[test]
fn a_hash_for_a_missing_file_is_refused() {
    let fixture = Fixture::new();
    let reply = write_bytes(
        &fixture,
        NESTED_NEW_FILE,
        Some(&hash(ORIGINAL.as_bytes())),
        BINARY.to_vec(),
    );
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    assert!(!fixture.root.path().join(NESTED_NEW_FILE).exists());
}

#[test]
fn bytes_past_the_file_limit_are_refused() {
    let fixture = Fixture::new();
    let too_large = vec![0; MAX_FILE_BYTES as usize + 1];
    let reply = write_bytes(&fixture, NESTED_NEW_FILE, None, too_large);
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    assert!(!fixture.root.path().join(NESTED_NEW_FILE).exists());
}
