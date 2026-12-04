#[cfg(all(unix, feature = "web-ui"))]
use std::fs::Permissions;
use std::fs::{self, File};
#[cfg(all(unix, feature = "web-ui"))]
use std::os::unix::fs::PermissionsExt;
#[cfg(all(unix, feature = "web-ui"))]
use std::time::Duration;

use caudra_agent::media_diff::{MediaKind, summarize};
#[cfg(all(unix, feature = "web-ui"))]
use caudra_browser::CdpError;
use caudra_browser::deck_export::{self, HANDOUT_IS_PDF, SLIDE_NUMBERS};
use caudra_config::BrowserConfig;
use caudra_files::fs::confined::{self, MAX_DRAWING_BYTES, MAX_FILE_BYTES};
use http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::super::drawing::{CHANGED, EXPORT_BUSY, EXPORT_UNAVAILABLE, NOT_TEXT};
use super::super::files::hash;
use super::super::git::NO_SUMMARY;
#[cfg(all(unix, feature = "web-ui"))]
use super::EXECUTABLE;
use super::write_bytes::write_bytes;
use super::{FILE, Fixture, git};
#[cfg(not(feature = "web-ui"))]
use crate::browser::NO_PRINT_PAGE;
use crate::projects::project_id;
use crate::test_server::Reply;
#[cfg(all(unix, feature = "web-ui"))]
use crate::{DRAIN_BUDGET, Limits, SERVE_LIMITS};

const DRAWING: &str = "flow.excalidraw";
const SUMMARY: &str = "git/summary";
const TITLE_ID: &str = "title";
const BEFORE: &str = "Sign in";
const AFTER: &str = "Log in";
const NEW_DRAWING: &str = "drawings/new.excalidraw";
const HASH_HEADER: &str = "x-caudra-content-hash";
const EXPORT: &str = "drawing/export";
/// A browser executable that is not there.
const NO_BROWSER: &str = "missing-chrome";
/// A browser executable that takes [`SLOW_START`] to start, then fails to.
#[cfg(all(unix, feature = "web-ui"))]
const SLOW_BROWSER: &str = "slow-chrome";
#[cfg(all(unix, feature = "web-ui"))]
const SHORT_LIFETIME: Duration = Duration::from_millis(100);
/// Past [`SHORT_LIFETIME`] and the drain budget after it, when a connection that holds nothing
/// open is dropped.
#[cfg(all(unix, feature = "web-ui"))]
const SLOW_START: Duration = DRAIN_BUDGET.saturating_mul(2);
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

fn scene(label: &str) -> String {
    json!({
        "type": "excalidraw",
        "elements": [{"id": TITLE_ID, "type": "text", "x": 0, "y": 0, "text": label}],
    })
    .to_string()
}

/// The index holds [`BEFORE`], the working tree [`AFTER`].
#[test_case("", BEFORE, AFTER; "working")]
#[test_case("&target=staged", "", BEFORE; "staged")]
fn a_drawing_diff_is_summarized_as_the_agent_summarizes_it(target: &str, old: &str, new: &str) {
    let fixture = Fixture::new();
    let path = fixture.root.path().join(DRAWING);
    fs::write(&path, scene(BEFORE)).unwrap();
    git(fixture.root.path(), &["add", DRAWING]);
    fs::write(&path, scene(AFTER)).unwrap();
    let side = |label: &str| (!label.is_empty()).then(|| scene(label));
    let (old, new) = (side(old), side(new));

    let reply = fixture.json(&format!("{SUMMARY}?path={DRAWING}{target}"));

    let expected = summarize(
        MediaKind::Drawing,
        old.as_deref().map(str::as_bytes),
        new.as_deref().map(str::as_bytes),
    )
    .unwrap();
    assert!(expected.text.contains(BEFORE), "{}", expected.text);
    assert_eq!(reply, serde_json::to_value(expected).unwrap());
}

#[test_case(DRAWING, "[]", StatusCode::UNPROCESSABLE_ENTITY; "a_side_that_is_no_drawing")]
#[test_case(FILE, "", StatusCode::UNSUPPORTED_MEDIA_TYPE; "a_file_of_another_kind")]
fn a_summary_is_refused_for_what_it_cannot_compare(path: &str, contents: &str, status: StatusCode) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(path), contents).unwrap();

    let reply = fixture.get(&format!("{SUMMARY}?path={path}"));

    assert_eq!(reply.status, status, "{}", reply.body);
    if status == StatusCode::UNSUPPORTED_MEDIA_TYPE {
        assert_eq!(refusal(&reply), NO_SUMMARY);
    }
}

/// Each is refused before the export reaches a browser.
#[test_case(Some("stale"), b"{}", json!({}), StatusCode::CONFLICT, CHANGED; "a_drawing_that_changed")]
#[test_case(None, &[0xff], json!({}), StatusCode::UNSUPPORTED_MEDIA_TYPE, NOT_TEXT; "a_drawing_that_is_not_text")]
#[test_case(None, b"{}", json!({"notes": "handout", "format": "png"}), StatusCode::BAD_REQUEST, HANDOUT_IS_PDF; "a_png_handout")]
#[test_case(None, b"{}", json!({"slides": [0]}), StatusCode::BAD_REQUEST, SLIDE_NUMBERS; "slide_zero")]
fn exports_refuse_what_they_cannot_print(
    held: Option<&str>,
    contents: &[u8],
    options: Value,
    status: StatusCode,
    message: &str,
) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DRAWING), contents).unwrap();
    let reply = fixture.post(
        EXPORT,
        json!({"path": DRAWING, "hash": held, "options": options}),
    );
    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(refusal(&reply), message);
}

/// Without the web UI's print page, or with it but no browser to print in, the server tells the
/// page to print the deck itself.
#[test]
fn a_server_with_nothing_to_print_in_leaves_the_print_to_the_page() {
    let cache = TempDir::new().unwrap();
    let browsing = BrowserConfig {
        executable: Some(cache.path().join(NO_BROWSER)),
        allow_unsandboxed: true,
        ..BrowserConfig::default()
    };
    let held = cache.path().to_owned();
    let fixture = Fixture::configured(move |projects| projects.browsing(browsing, held));
    fs::write(fixture.root.path().join(DRAWING), scene(BEFORE)).unwrap();

    let reply = fixture.post(EXPORT, json!({"path": DRAWING}));

    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(body["reason"], EXPORT_UNAVAILABLE);
    #[cfg(not(feature = "web-ui"))]
    assert_eq!(body["error"], NO_PRINT_PAGE);
}

/// A browser that takes past the connection's lifetime and its drain budget to start, as a cold
/// start does, still gets the export its answer rather than a dropped connection.
#[cfg(all(unix, feature = "web-ui"))]
#[test]
fn an_export_holds_its_connection_open_while_the_browser_starts() {
    let cache = TempDir::new().unwrap();
    let browser = cache.path().join(SLOW_BROWSER);
    fs::write(
        &browser,
        format!("#!/bin/sh\nsleep {}\n", SLOW_START.as_secs()),
    )
    .unwrap();
    fs::set_permissions(&browser, Permissions::from_mode(EXECUTABLE)).unwrap();
    let browsing = BrowserConfig {
        executable: Some(browser),
        allow_unsandboxed: true,
        filter_lists: Some(Vec::new()),
        ..BrowserConfig::default()
    };
    let held = cache.path().to_owned();
    let limits = Limits {
        lifetime: SHORT_LIFETIME,
        ..SERVE_LIMITS
    };
    let fixture =
        Fixture::configured_within(limits, move |projects| projects.browsing(browsing, held));
    fs::write(fixture.root.path().join(DRAWING), scene(BEFORE)).unwrap();

    let reply = fixture.post(EXPORT, json!({"path": DRAWING}));

    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.body
    );
    assert_eq!(refusal(&reply), CdpError::Closed.to_string());
}

#[test]
fn an_export_while_the_project_exports_is_refused_at_once_without_reading_the_drawing() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DRAWING), [0xff]).unwrap();
    let _running = deck_export::admit(&project_id(fixture.root.path()).unwrap()).unwrap();

    let reply = fixture.post(EXPORT, json!({"path": DRAWING}));

    assert_eq!(
        reply.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        reply.body
    );
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(
        (body["reason"].as_str(), body["error"].as_str()),
        (Some(EXPORT_BUSY), Some(deck_export::EXPORT_BUSY))
    );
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
