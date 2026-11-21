use std::fs;

use caudra_files::fs::confined::MAX_UPLOAD_BYTES;
use futures_util::stream;
use http::header::CONTENT_LENGTH;
use http::{Method, StatusCode};
use reqwest::Body;
use serde_json::{Value, json};
use test_case::test_case;

use super::super::upload::{MAX_CHECK_PATHS, TOO_MANY_PATHS};
use super::{BINARY, FILE, Fixture, NESTED_DIR, NESTED_NEW_FILE, ORIGINAL};
use crate::test_server::Reply;

const UPLOAD: &str = "upload";
const CHECK: &str = "upload/check";
const FREE: &str = "free.txt";
const BELOW_A_FILE: &str = "hello.txt/inside.txt";
const OUTSIDE: &str = "../outside.txt";

fn upload(fixture: &Fixture, path: &str, replace: bool, body: Body) -> Reply {
    let url = fixture.url(&format!("{UPLOAD}?path={path}&replace={replace}"));
    fixture.server.send(Method::PUT, &url, |request| {
        request.bearer_auth(&fixture.token).body(body)
    })
}

#[test]
fn upload_writes_the_bytes_and_the_folders_above_them() {
    let fixture = Fixture::new();
    let reply = upload(&fixture, NESTED_NEW_FILE, false, Body::from(BINARY));
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        json!({"bytes": BINARY.len()})
    );
    assert_eq!(
        fs::read(fixture.root.path().join(NESTED_NEW_FILE)).unwrap(),
        BINARY
    );
}

#[test_case(false, StatusCode::CONFLICT, ORIGINAL.as_bytes(); "kept")]
#[test_case(true, StatusCode::CREATED, BINARY; "replaced")]
fn upload_replaces_a_file_only_when_asked(replace: bool, status: StatusCode, expected: &[u8]) {
    let fixture = Fixture::new();
    let reply = upload(&fixture, FILE, replace, Body::from(BINARY));
    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(fs::read(fixture.root.path().join(FILE)).unwrap(), expected);
}

#[test_case(false; "kept")]
#[test_case(true; "replacing")]
fn upload_never_writes_over_a_folder(replace: bool) {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root.path().join(NESTED_DIR)).unwrap();
    let reply = upload(&fixture, NESTED_DIR, replace, Body::from(BINARY));
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert!(fixture.root.path().join(NESTED_DIR).is_dir());
}

#[test]
fn upload_refuses_a_path_outside_the_worktree() {
    let fixture = Fixture::new();
    let reply = upload(&fixture, OUTSIDE, false, Body::from(BINARY));
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert!(
        !fixture
            .root
            .path()
            .parent()
            .unwrap()
            .join("outside.txt")
            .exists()
    );
}

#[test]
fn upload_declared_past_the_limit_is_refused_unread() {
    let fixture = Fixture::new();
    let url = fixture.url(&format!("{UPLOAD}?path={FREE}"));
    let reply = fixture.server.send(Method::PUT, &url, |request| {
        request
            .bearer_auth(&fixture.token)
            .header(CONTENT_LENGTH, MAX_UPLOAD_BYTES + 1)
            .body(Body::wrap_stream(stream::pending::<
                Result<Vec<u8>, std::io::Error>,
            >()))
    });
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    assert!(!fixture.root.path().join(FREE).exists());
}

#[test]
fn check_names_what_an_upload_would_replace_or_never_write() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root.path().join(NESTED_DIR)).unwrap();
    let reply = fixture.ok(
        CHECK,
        json!({"paths": [FREE, NESTED_NEW_FILE, FILE, NESTED_DIR, BELOW_A_FILE, OUTSIDE]}),
    );
    assert_eq!(reply["existing"], json!([FILE]));
    let blocked: Vec<&str> = reply["blocked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|blocked| blocked["path"].as_str().unwrap())
        .collect();
    assert_eq!(blocked, [NESTED_DIR, BELOW_A_FILE, OUTSIDE]);
}

#[test]
fn check_refuses_too_many_paths() {
    let fixture = Fixture::new();
    let paths = vec![FREE; MAX_CHECK_PATHS + 1];
    fixture.refused(
        CHECK,
        json!({ "paths": paths }),
        StatusCode::BAD_REQUEST,
        TOO_MANY_PATHS,
    );
}
