use std::fs::{self, OpenOptions};
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;

use caudra_files::fs::confined::MAX_FILE_BYTES;
use http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, ETAG, RANGE, X_CONTENT_TYPE_OPTIONS,
};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use url::form_urlencoded;

use super::super::HASH_HEADER;
use super::super::preview::{
    CHANGED as VERSION_CHANGED, MAX_HASHED_BYTES, NO_STORE, NO_VERSION, NOT_STREAMED,
    TOO_LARGE_TO_HASH,
};
use super::{
    BYTE_RANGES, CLIP, CLIP_BYTES, DIAGRAM, Fixture, GITIGNORE, PLAY_TICKET, STYLED_SVG,
    UPDATE_FIXTURES, ticket_url,
};
use crate::media::{self, PLAYBACK_CACHE};
use crate::routes::NO_SNIFF;
use crate::test_server::{RawReply, Reply};

const PREVIEW: &str = "preview";
const HASH: &str = "hash";
const READ: &str = "read";
const PATH_FIELD: &str = "path";
const VERSION_FIELD: &str = "v";
const INCLUDE_IGNORED_FIELD: &str = "include_ignored";
const INCLUDED: &str = "true";
const PDF: &str = "manual.pdf";
const NEXT_PDF: &str = "manual.next";
#[cfg(unix)]
const LINKED_PDF: &str = "linked.pdf";
const OUTSIDE_PDF: &str = "../outside.pdf";
const PDF_HEADER: &[u8] = b"%PDF-1.7\n";
const PDF_TYPE: &str = "application/pdf";
const PAGE: &str = "page.html";
const HTML: &str = "<!doctype html><title>page</title>";
const SMALL_BYTES: u64 = 1024;
/// A mebibyte past the 8 MiB a read returns.
const LARGE_BYTES: u64 = MAX_FILE_BYTES + 1024 * 1024;
const NOT_A_VERSION: &str = "0123456789abcdef0123456789abcdef";
const PLAYED_VERSION: &str = "&v=";
const GROWN: &[u8] = b"more";
const PADDING: u8 = 0;
const PREVIEW_FIXTURE: &str = "web/src/workbench/fixtures/preview.json";
/// The version the fixture names in place of the one a probe reads from the file's metadata,
/// which differs on every run.
const FIXTURE_VERSION: &str = "00112233445566778899aabbccddeeff";

/// `route` for the file at `path`, with `pairs` after it.
fn query(route: &str, path: &str, pairs: &[(&str, &str)]) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair(PATH_FIELD, path);
    query.extend_pairs(pairs);
    format!("{route}?{}", query.finish())
}

/// A PDF of `bytes`, all zeros after its header.
fn write_pdf(path: &Path, bytes: u64) {
    fs::write(path, PDF_HEADER).unwrap();
    OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(bytes)
        .unwrap();
}

fn probe(fixture: &Fixture, path: &str, pairs: &[(&str, &str)]) -> Reply {
    fixture.server.send(
        Method::HEAD,
        &fixture.url(&query(PREVIEW, path, pairs)),
        |request| request.bearer_auth(&fixture.token),
    )
}

/// The version a probe of `path` names in its entity tag.
fn version(fixture: &Fixture, path: &str, pairs: &[(&str, &str)]) -> String {
    let reply = probe(fixture, path, pairs);
    assert_eq!(reply.status, StatusCode::OK);
    reply.headers[ETAG]
        .to_str()
        .unwrap()
        .trim_matches('"')
        .to_owned()
}

fn preview(fixture: &Fixture, path: &str, version: &str, range: &str) -> RawReply {
    fixture.server.send_raw(
        Some(fixture.server.origin()),
        Method::GET,
        &fixture.url(&query(PREVIEW, path, &[(VERSION_FIELD, version)])),
        |request| request.bearer_auth(&fixture.token).header(RANGE, range),
    )
}

fn rewritten_in_place(path: &Path) {
    fs::write(path, PDF_HEADER).unwrap();
}

fn replaced(path: &Path) {
    let next = path.with_file_name(NEXT_PDF);
    write_pdf(&next, LARGE_BYTES);
    fs::rename(next, path).unwrap();
}

#[test]
fn a_pdf_past_8_mib_streams_the_ranges_a_viewer_asks_for() {
    let fixture = Fixture::new();
    write_pdf(&fixture.root.path().join(PDF), LARGE_BYTES);
    assert_eq!(
        fixture.get(&query(READ, PDF, &[])).status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let probed = probe(&fixture, PDF, &[]);
    assert_eq!(probed.status, StatusCode::OK);
    assert_eq!(probed.headers[CONTENT_TYPE], PDF_TYPE);
    assert_eq!(
        probed.headers[CONTENT_LENGTH],
        LARGE_BYTES.to_string().as_str()
    );
    assert_eq!(probed.headers[ACCEPT_RANGES], BYTE_RANGES);
    let tag = probed.headers[ETAG].to_str().unwrap();
    let version = tag.trim_matches('"');
    let past_a_read = MAX_FILE_BYTES + 1;
    for (range, from, to, body) in [
        ("bytes=0-4".to_owned(), 0, 4, PDF_HEADER[..5].to_vec()),
        (
            format!("bytes={past_a_read}-{}", past_a_read + 3),
            past_a_read,
            past_a_read + 3,
            vec![PADDING; 4],
        ),
        (
            "bytes=-2".to_owned(),
            LARGE_BYTES - 2,
            LARGE_BYTES - 1,
            vec![PADDING; 2],
        ),
    ] {
        let reply = preview(&fixture, PDF, version, &range);
        assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(reply.body, body, "{range}");
        assert_eq!(
            reply.headers[CONTENT_RANGE],
            format!("bytes {from}-{to}/{LARGE_BYTES}").as_str()
        );
        assert_eq!(reply.headers[CONTENT_TYPE], PDF_TYPE);
        assert_eq!(reply.headers[ETAG], tag);
        assert_eq!(reply.headers[CACHE_CONTROL], PLAYBACK_CACHE);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], media::CSP);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
    }
    assert_eq!(
        preview(&fixture, PDF, version, &format!("bytes={LARGE_BYTES}-")).status,
        StatusCode::RANGE_NOT_SATISFIABLE
    );
}

#[test_case(PREVIEW ; "preview")]
#[test_case(HASH ; "hash")]
fn a_read_of_a_version_names_one(route: &str) {
    let fixture = Fixture::new();
    write_pdf(&fixture.root.path().join(PDF), SMALL_BYTES);
    let reply = fixture.get(&query(route, PDF, &[]));
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert!(reply.body.contains(NO_VERSION), "{}", reply.body);
}

#[test_case(rewritten_in_place ; "an_in_place_write")]
#[test_case(replaced ; "a_rename_over_it")]
fn a_version_the_file_has_left_is_refused(change: fn(&Path)) {
    let fixture = Fixture::new();
    let path = fixture.root.path().join(PDF);
    write_pdf(&path, LARGE_BYTES);
    let before = version(&fixture, PDF, &[]);
    assert_eq!(
        preview(&fixture, PDF, &before, "bytes=0-4").status,
        StatusCode::PARTIAL_CONTENT
    );
    change(&path);
    for route in [PREVIEW, HASH] {
        let reply = fixture.get(&query(route, PDF, &[(VERSION_FIELD, &before)]));
        assert_eq!(reply.status, StatusCode::PRECONDITION_FAILED, "{route}");
        assert!(reply.body.contains(VERSION_CHANGED), "{}", reply.body);
    }
    assert_ne!(version(&fixture, PDF, &[]), before);
}

#[test_case(PAGE, HTML ; "html")]
#[test_case(DIAGRAM, STYLED_SVG ; "svg")]
fn only_a_pdf_audio_or_video_streams(path: &str, contents: &str) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(path), contents).unwrap();
    assert_eq!(
        probe(&fixture, path, &[]).status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let reply = fixture.get(&query(PREVIEW, path, &[(VERSION_FIELD, NOT_A_VERSION)]));
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(reply.body.contains(NOT_STREAMED), "{}", reply.body);
}

#[test]
fn an_ignored_file_streams_only_while_ignored_files_show() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(GITIGNORE), format!("{PDF}\n")).unwrap();
    write_pdf(&fixture.root.path().join(PDF), SMALL_BYTES);
    let ignored = [(INCLUDE_IGNORED_FIELD, INCLUDED)];
    assert_eq!(probe(&fixture, PDF, &[]).status, StatusCode::NOT_FOUND);
    let version = version(&fixture, PDF, &ignored);
    for route in [PREVIEW, HASH] {
        let hidden = fixture.get(&query(route, PDF, &[(VERSION_FIELD, &version)]));
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{route}");
        let shown = fixture.get(&query(route, PDF, &[(VERSION_FIELD, &version), ignored[0]]));
        assert_eq!(shown.status, StatusCode::OK, "{route}");
    }
}

#[test_case(OUTSIDE_PDF ; "a_parent_path")]
#[cfg_attr(unix, test_case(LINKED_PDF ; "a_link_out_of_the_worktree"))]
fn a_file_out_of_the_worktree_is_forbidden(path: &str) {
    let fixture = Fixture::new();
    let outside = TempDir::new().unwrap();
    write_pdf(&outside.path().join(PDF), SMALL_BYTES);
    #[cfg(unix)]
    symlink(
        outside.path().join(PDF),
        fixture.root.path().join(LINKED_PDF),
    )
    .unwrap();
    assert_eq!(probe(&fixture, path, &[]).status, StatusCode::FORBIDDEN);
    for route in [PREVIEW, HASH] {
        let reply = fixture.get(&query(route, path, &[(VERSION_FIELD, NOT_A_VERSION)]));
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{route}");
    }
}

#[test]
fn a_play_ticket_for_a_version_plays_only_that_version_until_sign_out() {
    let fixture = Fixture::new();
    let clip = fixture.root.path().join(CLIP);
    fs::write(&clip, CLIP_BYTES).unwrap();
    let device = fixture.server.device_id(&fixture.token);
    let version = version(&fixture, CLIP, &[]);
    assert_eq!(
        fixture
            .post(PLAY_TICKET, json!({"path": CLIP, "v": NOT_A_VERSION}))
            .status,
        StatusCode::PRECONDITION_FAILED
    );
    let url = ticket_url(&fixture, PLAY_TICKET, json!({"path": CLIP, "v": version}));
    assert!(url.contains(&format!("{PLAYED_VERSION}{version}")), "{url}");
    let play = |url: &str| {
        fixture
            .server
            .send_without_origin(Method::GET, url, |request| request)
            .status
    };
    assert_eq!(play(&url), StatusCode::OK);
    assert_eq!(
        play(&url.replacen(&version, NOT_A_VERSION, 1)),
        StatusCode::UNAUTHORIZED
    );
    fs::write(&clip, [CLIP_BYTES, GROWN].concat()).unwrap();
    assert_eq!(play(&url), StatusCode::PRECONDITION_FAILED);
    fixture.server.sign_out(&device);
    assert_eq!(play(&url), StatusCode::UNAUTHORIZED);
}

#[test]
fn a_version_hashes_as_a_read_of_it_does() {
    let fixture = Fixture::new();
    write_pdf(&fixture.root.path().join(PDF), SMALL_BYTES);
    let version = version(&fixture, PDF, &[]);
    let read = fixture.get(&query(READ, PDF, &[]));
    let reply = fixture.get(&query(HASH, PDF, &[(VERSION_FIELD, &version)]));
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        json!({
            "version": version,
            "bytes": SMALL_BYTES,
            "sha256": read.headers[HASH_HEADER].to_str().unwrap(),
        })
    );
}

/// What the web reads of a file it streams, its probe's headers and its hash at the version
/// the probe named, as the web's fixture holds them.
#[test]
fn a_probe_and_a_hash_reply_as_the_web_fixture_holds_them() {
    let fixture = Fixture::new();
    write_pdf(&fixture.root.path().join(PDF), SMALL_BYTES);
    let probed = probe(&fixture, PDF, &[]);
    assert_eq!(probed.status, StatusCode::OK);
    let version = probed.headers[ETAG].to_str().unwrap().trim_matches('"');
    let hashed = fixture.get(&query(HASH, PDF, &[(VERSION_FIELD, version)]));
    assert_eq!(hashed.status, StatusCode::OK, "{}", hashed.body);
    let value = json!({
        "probe": {
            CONTENT_TYPE.as_str(): probed.headers[CONTENT_TYPE].to_str().unwrap(),
            CONTENT_LENGTH.as_str(): probed.headers[CONTENT_LENGTH].to_str().unwrap(),
            ETAG.as_str(): probed.headers[ETAG].to_str().unwrap(),
        },
        "hash": serde_json::from_str::<Value>(&hashed.body).unwrap(),
    });
    let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap())
        .replace(version, FIXTURE_VERSION);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(PREVIEW_FIXTURE);
    if std::env::var_os(UPDATE_FIXTURES).is_some() {
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(fs::read_to_string(path).unwrap(), rendered);
}

#[test]
fn a_file_past_4_gib_is_not_hashed() {
    let fixture = Fixture::new();
    write_pdf(&fixture.root.path().join(PDF), MAX_HASHED_BYTES + 1);
    let version = version(&fixture, PDF, &[]);
    let reply = fixture.get(&query(HASH, PDF, &[(VERSION_FIELD, &version)]));
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(reply.body.contains(TOO_LARGE_TO_HASH), "{}", reply.body);
}
