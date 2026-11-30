use std::fs::{self, File};

use caudra_files::fs::confined::{self, MAX_DRAWING_BYTES, MAX_FILE_BYTES};
use http::StatusCode;
use serde_json::{Value, json};
use test_case::test_case;

use super::super::files::hash;
use super::write_bytes::write_bytes;
use super::{FILE, Fixture};
use crate::test_server::Reply;

const DRAWING: &str = "flow.excalidraw";
const NEW_DRAWING: &str = "drawings/new.excalidraw";
const HASH_HEADER: &str = "x-caudra-content-hash";
/// A character JSON writes as `\u0001`.
const ESCAPED: &str = "\u{1}";
/// Between the bound of other files and the bound of drawings.
const DRAWING_PAST_FILE_BOUND: usize = MAX_FILE_BYTES as usize + 1024;

fn sized(fixture: &Fixture, path: &str, size: u64) {
    File::create(fixture.root.path().join(path))
        .unwrap()
        .set_len(size)
        .unwrap();
}

fn refusal(reply: &Reply) -> Value {
    serde_json::from_str::<Value>(&reply.body).unwrap()["error"].clone()
}

#[test_case(DRAWING, MAX_FILE_BYTES + 1, StatusCode::OK; "drawing_past_the_file_bound")]
#[test_case(DRAWING, MAX_DRAWING_BYTES, StatusCode::OK; "drawing_at_its_bound")]
#[test_case(DRAWING, MAX_DRAWING_BYTES + 1, StatusCode::PAYLOAD_TOO_LARGE; "drawing_past_its_bound")]
#[test_case(FILE, MAX_FILE_BYTES + 1, StatusCode::PAYLOAD_TOO_LARGE; "other_file_past_the_file_bound")]
fn reads_hold_a_drawing_to_its_own_bound(path: &str, size: u64, status: StatusCode) {
    let fixture = Fixture::new();
    sized(&fixture, path, size);
    let reply = fixture.get(&format!("read?path={path}"));
    assert_eq!(reply.status, status);
    if status == StatusCode::OK {
        let expected = hash(&vec![0; size as usize]);
        assert_eq!(reply.headers[HASH_HEADER], expected.as_str());
    } else {
        assert_eq!(refusal(&reply), confined::too_large(path).to_string());
    }
}

#[test_case(DRAWING, DRAWING_PAST_FILE_BOUND, StatusCode::OK; "drawing_past_the_file_bound")]
#[test_case(DRAWING, MAX_DRAWING_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE; "drawing_past_its_bound")]
#[test_case(FILE, MAX_FILE_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE; "other_file_past_the_file_bound")]
fn byte_saves_hold_a_drawing_to_its_own_bound(path: &str, size: usize, status: StatusCode) {
    let fixture = Fixture::new();
    let original = vec![b'a'; DRAWING_PAST_FILE_BOUND];
    fs::write(fixture.root.path().join(path), &original).unwrap();
    let body = vec![b'b'; size];
    let reply = write_bytes(&fixture, path, Some(&hash(&original)), body.clone());
    assert_eq!(reply.status, status, "{}", reply.body);
    let held = fs::read(fixture.root.path().join(path)).unwrap();
    if status == StatusCode::OK {
        assert_eq!(held, body);
    } else {
        assert_eq!(refusal(&reply), confined::too_large(path).to_string());
        assert_eq!(held, original);
    }
}

#[test_case(NEW_DRAWING, DRAWING_PAST_FILE_BOUND, StatusCode::CREATED; "drawing_past_the_file_bound")]
#[test_case(NEW_DRAWING, MAX_DRAWING_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE; "drawing_past_its_bound")]
#[test_case("new.bin", MAX_FILE_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE; "other_file_past_the_file_bound")]
fn new_byte_files_hold_a_drawing_to_its_own_bound(path: &str, size: usize, status: StatusCode) {
    let fixture = Fixture::new();
    let reply = write_bytes(&fixture, path, None, vec![b'b'; size]);
    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(
        fixture.root.path().join(path).exists(),
        status == StatusCode::CREATED
    );
}

/// Text that JSON escapes most, six bytes for each of its own.
fn escaping(size: usize) -> String {
    ESCAPED.repeat(size)
}

#[test_case(DRAWING, MAX_DRAWING_BYTES as usize, StatusCode::OK; "drawing_at_its_bound")]
#[test_case(DRAWING, MAX_DRAWING_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE; "drawing_past_its_bound")]
#[test_case(FILE, MAX_FILE_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE; "other_file_past_the_file_bound")]
fn text_saves_hold_a_drawing_to_its_own_bound(path: &str, size: usize, status: StatusCode) {
    let fixture = Fixture::new();
    let original = "a".repeat(DRAWING_PAST_FILE_BOUND);
    fs::write(fixture.root.path().join(path), &original).unwrap();
    let contents = escaping(size);
    let reply = fixture.post(
        "write",
        json!({"path": path, "contents": contents, "expected_hash": hash(original.as_bytes())}),
    );
    assert_eq!(reply.status, status, "{}", reply.body);
    let held = fs::read_to_string(fixture.root.path().join(path)).unwrap();
    if status == StatusCode::OK {
        assert_eq!(held, contents);
    } else {
        assert_eq!(refusal(&reply), confined::too_large(path).to_string());
        assert_eq!(held, original);
    }
}

#[test_case(NEW_DRAWING, MAX_DRAWING_BYTES as usize, StatusCode::CREATED; "drawing_at_its_bound")]
#[test_case(NEW_DRAWING, MAX_DRAWING_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE; "drawing_past_its_bound")]
#[test_case("new.txt", MAX_FILE_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE; "other_file_past_the_file_bound")]
fn new_text_files_hold_a_drawing_to_its_own_bound(path: &str, size: usize, status: StatusCode) {
    let fixture = Fixture::new();
    let contents = escaping(size);
    let reply = fixture.post(
        "create",
        json!({"path": path, "contents": contents, "parents": true}),
    );
    assert_eq!(reply.status, status, "{}", reply.body);
    let created = fs::read_to_string(fixture.root.path().join(path));
    if status == StatusCode::CREATED {
        assert_eq!(created.unwrap(), contents);
    } else {
        assert_eq!(refusal(&reply), confined::too_large(path).to_string());
        assert!(created.is_err());
    }
}

#[test]
fn other_routes_keep_the_bound_of_other_files() {
    let fixture = Fixture::new();
    let past_their_bound = escaping(MAX_FILE_BYTES as usize / 2);
    let reply = fixture.post("rename", json!({"from": FILE, "to": past_their_bound}));
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
}
