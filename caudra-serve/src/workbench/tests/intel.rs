#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::thread;
use std::time::Instant;
use std::{env, fs};

use caudra_code_intel::{IndexState, hub};
use caudra_config::CodeIntelConfig;
use futures_util::{SinkExt, StreamExt};
use http::{Method, StatusCode};
use serde_json::{Value, json};
#[cfg(unix)]
use tempfile::TempDir;
use test_case::test_case;
use tokio::runtime::Builder;
use tokio::time::timeout;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};
use url::form_urlencoded;
use workcell_code_intel::PositionEncoding;

use super::{Fixture, REFUSED_SOCKET, SOCKET_DEADLINE, Socket, frame, socket, socket_request};
use crate::node::SELF_PREFIX;
use crate::workbench::CaudraDirs;
use crate::workbench::intel::stream::MAX_OPEN_DOCUMENTS;
use crate::workbench::intel::{IGNORED_PATH, MAX_DOCUMENT_BYTES, NOT_ANALYSED};

const SOURCE: &str = "main.rs";
const DISK: &str = "fn target() {}\nfn caller() { /*\u{1f600}*/ target(); }\n";
const DRAFT: &str = "fn draft() {}\nfn caller() { draft(); }\n";
const BROKEN: &str = "fn draft() { let x = 1 }\n";
const MISSING_SEMICOLON: &str = "missing `;`";
const INTEL: &str = "intel";
const READY: &str = "ready";
const SNAPSHOT: &str = "snapshot";
const ACK: &str = "ack";
const ERROR: &str = "error";
const DIAGNOSTICS: &str = "diagnostics";
const CLEARED: &str = "cleared";
const OVERLAY: &str = "overlay";
const LIMIT_EXCEEDED: &str = "limitExceeded";
const REVISION_MISMATCH: &str = "revisionMismatch";
const INVALID_PATH: &str = "invalidPath";
const EVENTS: usize = 1024;
const UNSUPPORTED: &str = "notes.txt";
const UNSUPPORTED_CODE: &str = "unsupported";
const CONCURRENT_QUERIES: usize = 8;
const LAST_REVISION: u64 = 32;
const CONFIG_DIRECTORY: &str = "caudra-config";

fn fixture() -> Fixture {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(SOURCE), DISK).unwrap();
    fixture
}

/// A worktree in the temp directory, which this node takes for its scratch root.
fn inside_scratch() -> Fixture {
    Fixture::configured(|projects| {
        let temp = env::temp_dir();
        projects.with_caudra_dirs(CaudraDirs::at(temp.join(CONFIG_DIRECTORY), temp))
    })
}

/// Waits for the first crawl, before which only per-file queries answer.
fn crawled(fixture: &Fixture) {
    let root = hub()
        .root(fixture.root.path(), CodeIntelConfig::default().max_files)
        .unwrap();
    let events = root.subscribe(None, PositionEncoding::Utf16, EVENTS);
    let deadline = Instant::now() + SOCKET_DEADLINE;
    while root.status().state != IndexState::Ready {
        events.recv_deadline(deadline).unwrap();
    }
}

async fn input(socket: &mut Socket, input: Value) {
    socket
        .send(Message::Text(input.to_string().into()))
        .await
        .unwrap();
}

async fn until(socket: &mut Socket, kind: &str) -> Value {
    timeout(SOCKET_DEADLINE, async {
        loop {
            let value = frame(socket).await;
            if value["type"] == kind {
                return value;
            }
            assert_ne!(value["type"], ERROR, "{value}");
        }
    })
    .await
    .unwrap()
}

async fn connected(fixture: &Fixture, ticket: &str) -> (Socket, Value) {
    let mut socket = socket(fixture, INTEL, ticket).await;
    let ready = frame(&mut socket).await;
    assert_eq!(ready["type"], READY);
    assert_eq!(frame(&mut socket).await["type"], SNAPSHOT);
    (socket, ready)
}

#[test_case("intel/status"; "intel_status_auth")]
#[test_case("intel/hover?path=main.rs&line=0&character=3"; "intel_query_auth")]
fn intel_reads_require_authentication(path: &str) {
    let fixture = fixture();
    let reply = fixture
        .server
        .send(Method::GET, &fixture.url(path), |request| request);
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[test_case((); "intel_requires_ticket")]
fn intel_upgrade_requires_ticket(_: ()) {
    let fixture = fixture();
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let Err(SocketError::Http(response)) =
            connect_async(socket_request(&fixture, INTEL, "invalid")).await
        else {
            panic!("{REFUSED_SOCKET}")
        };
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    });
}

#[test_case((); "intel_definition_hover_symbols_and_completion")]
fn intel_queries_disk_with_utf16_positions(_: ()) {
    let fixture = fixture();
    crawled(&fixture);
    let definition = fixture.json("intel/definition?path=main.rs&line=1&character=22");
    assert_eq!(definition["kind"], "definition");
    assert_eq!(definition["result"][0]["name"], "target");
    assert_eq!(
        definition["result"][0]["selectionRange"]["start"],
        json!({"line": 0, "character": 3})
    );
    assert_eq!(definition["provider"], "graph");
    assert!(definition["indexGeneration"].as_u64().unwrap() > 0);
    assert_eq!(definition["stale"], false);
    let hover = fixture.json("intel/hover?path=main.rs&line=1&character=22");
    assert_eq!(hover["result"]["symbols"][0]["name"], "target");
    let symbols = fixture.json("intel/workspace-symbols?query=&limit=1");
    assert_eq!(symbols["result"].as_array().unwrap().len(), 1);
    assert_eq!(symbols["truncated"], true);
    let references =
        fixture.json("intel/references?path=main.rs&line=0&character=4&includeDeclaration=true");
    assert!(references["result"].as_array().unwrap().len() >= 2);
    let completion = fixture.json("intel/completion?path=main.rs&line=1&character=23");
    assert_eq!(completion["result"]["items"][0]["label"], "target");
}

#[test_case(SOURCE, true, true; "intel_file_indexed")]
#[test_case("notes.unknown", false, false; "intel_file_unsupported")]
fn intel_file_says_whether_it_can_be_analysed(path: &str, supported: bool, indexed: bool) {
    let fixture = fixture();
    fs::write(fixture.root.path().join("notes.unknown"), DISK).unwrap();
    crawled(&fixture);
    assert_eq!(
        fixture.json(&format!("intel/file?path={path}")),
        json!({"supported": supported, "indexed": indexed})
    );
}

#[test_case("ignored.rs"; "intel_ignored_file")]
#[test_case("target/main.rs"; "intel_file_in_an_ignored_folder")]
fn intel_skips_ignored_files(path: &str) {
    let fixture = fixture();
    let root = fixture.root.path();
    fs::write(root.join(".gitignore"), "ignored.rs\ntarget/\n").unwrap();
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join(path), DISK).unwrap();
    let reply = fixture.get(&format!("intel/document-symbols?path={path}"));
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(body["error"], IGNORED_PATH);
}

#[test_case("../outside.rs"; "intel_parent_path")]
#[test_case("/etc/passwd"; "intel_absolute_path")]
#[test_case(".git/config"; "intel_git_metadata")]
#[test_case("dir//main.rs"; "intel_noncanonical_path")]
fn intel_paths_are_confined(path: &str) {
    let fixture = fixture();
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("path", path)
        .finish();
    assert_eq!(
        fixture
            .get(&format!("intel/document-symbols?{query}"))
            .status,
        StatusCode::FORBIDDEN
    );
    let ticket = fixture.ticket(INTEL);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let (mut socket, _) = connected(&fixture, &ticket).await;
        input(
            &mut socket,
            json!({"op": "open", "path": path, "revision": 1, "text": DISK}),
        )
        .await;
        assert_eq!(until(&mut socket, ERROR).await["code"], INVALID_PATH);
    });
}

#[cfg(unix)]
#[test_case((); "intel_symlink_escape")]
fn intel_rejects_escaping_symlinks(_: ()) {
    let fixture = fixture();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join(SOURCE), DISK).unwrap();
    symlink(
        outside.path().join(SOURCE),
        fixture.root.path().join("linked.rs"),
    )
    .unwrap();
    assert_eq!(
        fixture.get("intel/document-symbols?path=linked.rs").status,
        StatusCode::FORBIDDEN
    );
    let ticket = fixture.ticket(INTEL);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let (mut socket, _) = connected(&fixture, &ticket).await;
        input(
            &mut socket,
            json!({"op":"open", "path":"linked.rs", "revision":1, "text":DRAFT}),
        )
        .await;
        assert_eq!(until(&mut socket, ERROR).await["code"], INVALID_PATH);
    });
}

#[test_case((); "intel_overlay_ack_diagnostics_resync_reconnect")]
fn intel_changes_are_ordered_and_private(_: ()) {
    let fixture = fixture();
    let first = fixture.ticket(INTEL);
    let second = fixture.ticket(INTEL);
    let reconnect = fixture.ticket(INTEL);
    let other_device = fixture.server.device_token();
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (mut first, ready, mut second, second_ready) = runtime.block_on(async {
        let (mut first, ready) = connected(&fixture, &first).await;
        let (second, second_ready) = connected(&fixture, &second).await;
        input(
            &mut first,
            json!({"op":"open", "path":SOURCE, "revision":1, "text":DRAFT}),
        )
        .await;
        assert_eq!(until(&mut first, ACK).await["revision"], 1);
        (first, ready, second, second_ready)
    });
    let connection = ready["connection"].as_str().unwrap();
    let own_query = format!("intel/document-symbols?path={SOURCE}&connection={connection}");
    let own = fixture.json(&own_query);
    assert_eq!(own["result"][0]["name"], "draft");
    assert_eq!(own["revision"], 1);
    assert_eq!(own["epoch"], ready["epoch"]);
    let other = fixture.json(&format!(
        "intel/document-symbols?path={SOURCE}&connection={}",
        second_ready["connection"].as_str().unwrap()
    ));
    assert_eq!(other["result"][0]["name"], "target");
    assert!(other.get("revision").is_none());
    let refused = fixture
        .server
        .send(Method::GET, &fixture.url(&own_query), |request| {
            request.bearer_auth(&other_device)
        });
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(
        fixture.json(&format!("intel/document-symbols?path={SOURCE}"))["result"][0]["name"],
        "target"
    );
    runtime.block_on(async {
        input(
            &mut first,
            json!({"op":"change", "path":SOURCE, "baseRevision":0, "revision":2, "text":BROKEN}),
        )
        .await;
        assert_eq!(until(&mut first, ERROR).await["code"], REVISION_MISMATCH);
        input(
            &mut first,
            json!({"op":"change", "path":SOURCE, "baseRevision":1, "revision":2, "text":BROKEN}),
        )
        .await;
        assert_eq!(until(&mut first, ACK).await["revision"], 2);
        let report = until(&mut first, DIAGNOSTICS).await;
        assert_eq!(report["scope"], OVERLAY);
        assert_eq!(report["revision"], 2);
        assert!(
            report["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["message"] == MISSING_SEMICOLON)
        );
        input(&mut first, json!({"op":"resync"})).await;
        let snapshot = until(&mut first, SNAPSHOT).await;
        assert!(snapshot["seq"].as_u64().unwrap() >= report["seq"].as_u64().unwrap());
        assert!(
            snapshot["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|report| report["scope"] == OVERLAY && report["revision"] == 2)
        );
        input(&mut second, json!({"op":"resync"})).await;
        let snapshot = until(&mut second, SNAPSHOT).await;
        assert!(
            snapshot["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .all(|report| report["scope"] != OVERLAY)
        );
        input(&mut first, json!({"op":"close", "path":SOURCE})).await;
        assert_eq!(until(&mut first, CLEARED).await["scope"], OVERLAY);
        first.close(None).await.unwrap();
        let (mut fresh, fresh_ready) = connected(&fixture, &reconnect).await;
        assert_ne!(fresh_ready["epoch"], ready["epoch"]);
        input(&mut fresh, json!({"op":"resync"})).await;
        let snapshot = until(&mut fresh, SNAPSHOT).await;
        assert!(
            snapshot["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .all(|report| report["scope"] != OVERLAY)
        );
    });
}

#[test_case((); "intel_document_bytes_limit")]
fn intel_rejects_oversized_documents_and_keeps_serving(_: ()) {
    let fixture = fixture();
    let ticket = fixture.ticket(INTEL);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let (mut socket, _) = connected(&fixture, &ticket).await;
        input(&mut socket, json!({"op":"open", "path":SOURCE, "revision":1, "text":"x".repeat(MAX_DOCUMENT_BYTES + 1)})).await;
        assert_eq!(until(&mut socket, ERROR).await["code"], LIMIT_EXCEEDED);
        input(&mut socket, json!({"op":"open", "path":SOURCE, "revision":1, "text":DISK})).await;
        assert_eq!(until(&mut socket, ACK).await["revision"], 1);
    });
}

#[test_case((); "intel_disabled")]
fn intel_web_false_refuses_queries_and_tickets(_: ()) {
    let fixture = Fixture::with_code_intel(CodeIntelConfig {
        web: false,
        ..CodeIntelConfig::default()
    });
    assert_eq!(
        fixture.json("intel/status"),
        json!({"enabled":false, "state":"disabled"})
    );
    assert_eq!(
        fixture.get("intel/document-symbols?path=main.rs").status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        fixture.post("intel/ticket", json!({})).status,
        StatusCode::CONFLICT
    );
}

#[test_case(Fixture::new(), Some("scratch"); "intel_caudra_scratch")]
#[test_case(Fixture::new(), Some("plans"); "intel_caudra_plans")]
#[test_case(inside_scratch(), None; "intel_worktree_inside_scratch")]
fn intel_skips_caudra_and_scratch_folders(fixture: Fixture, mount: Option<&str>) {
    let id = match mount {
        Some(kind) => {
            fixture.json("caudra");
            format!("caudra.{kind}.{}", fixture.id)
        }
        None => fixture.id.clone(),
    };
    let get = |suffix: &str| {
        fixture.server.send(
            Method::GET,
            &format!("{SELF_PREFIX}/worktrees/{id}/{suffix}"),
            |request| request.bearer_auth(&fixture.token),
        )
    };

    let status = get("intel/status");
    let file = get(&format!("intel/file?path={SOURCE}"));

    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    assert_eq!(
        serde_json::from_str::<Value>(&status.body).unwrap(),
        json!({"enabled": false, "state": "unavailable", "reason": NOT_ANALYSED})
    );
    assert_eq!(file.status, StatusCode::NOT_FOUND, "{}", file.body);
    assert_eq!(
        serde_json::from_str::<Value>(&file.body).unwrap()["error"],
        NOT_ANALYSED
    );
}

#[test_case((); "intel_open_document_limit")]
fn intel_limits_open_documents_and_releases_closed_slots(_: ()) {
    let fixture = fixture();
    let ticket = fixture.ticket(INTEL);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let (mut socket, _) = connected(&fixture, &ticket).await;
        for index in 0..=MAX_OPEN_DOCUMENTS {
            input(
                &mut socket,
                json!({"op":"open", "path":format!("buffer{index}.rs"), "revision":1, "text":DISK}),
            )
            .await;
            if index == MAX_OPEN_DOCUMENTS {
                assert_eq!(until(&mut socket, ERROR).await["code"], LIMIT_EXCEEDED);
            } else {
                assert_eq!(until(&mut socket, ACK).await["revision"], 1);
            }
        }
        input(&mut socket, json!({"op":"close", "path":"buffer0.rs"})).await;
        until(&mut socket, CLEARED).await;
        input(
            &mut socket,
            json!({"op":"open", "path":SOURCE, "revision":1, "text":DISK}),
        )
        .await;
        assert_eq!(until(&mut socket, ACK).await["revision"], 1);
    });
}

#[test_case((); "intel_pipeline_revisions")]
fn intel_pipelined_changes_keep_diagnostic_revisions(_: ()) {
    let fixture = fixture();
    let ticket = fixture.ticket(INTEL);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let (mut socket, _) = connected(&fixture, &ticket).await;
        input(
            &mut socket,
            json!({"op":"open", "path":SOURCE, "revision":1, "text":BROKEN}),
        )
        .await;
        input(
            &mut socket,
            json!({"op":"change", "path":SOURCE, "baseRevision":1, "revision":2, "text":DRAFT}),
        )
        .await;
        input(
            &mut socket,
            json!({"op":"change", "path":SOURCE, "baseRevision":2, "revision":3, "text":BROKEN}),
        )
        .await;
        for revision in 1..=3 {
            assert_eq!(until(&mut socket, ACK).await["revision"], revision);
            let diagnostics = until(&mut socket, DIAGNOSTICS).await;
            assert_eq!(diagnostics["revision"], revision);
            assert_eq!(
                diagnostics["items"].as_array().unwrap().is_empty(),
                revision == 2
            );
        }
    });
}

#[test_case(false; "intel_disconnect_forgets_owner")]
#[test_case(true; "intel_revocation_forgets_owner")]
fn intel_closed_connections_cannot_be_queried(revoke: bool) {
    let fixture = fixture();
    let ticket = fixture.ticket(INTEL);
    let device = fixture.server.device_id(&fixture.token);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (mut socket, ready) = runtime.block_on(async {
        let (mut socket, ready) = connected(&fixture, &ticket).await;
        input(
            &mut socket,
            json!({"op":"open", "path":SOURCE, "revision":1, "text":DRAFT}),
        )
        .await;
        until(&mut socket, ACK).await;
        (socket, ready)
    });
    if revoke {
        fixture.server.sign_out(&device);
    }
    runtime.block_on(async {
        if !revoke {
            socket.close(None).await.unwrap();
        }
        timeout(SOCKET_DEADLINE, async {
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        })
        .await
        .unwrap();
    });
    let query = format!(
        "intel/document-symbols?path={SOURCE}&connection={}",
        ready["connection"].as_str().unwrap()
    );
    let token = if revoke {
        fixture.server.device_token()
    } else {
        fixture.token.clone()
    };
    let reply = fixture
        .server
        .send(Method::GET, &fixture.url(&query), |request| {
            request.bearer_auth(&token)
        });
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
}

#[test_case((); "intel_refusal_names_its_document")]
fn intel_a_refused_document_is_named_and_the_connection_keeps_serving(_: ()) {
    let fixture = fixture();
    let ticket = fixture.ticket(INTEL);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let (mut socket, _) = connected(&fixture, &ticket).await;
        input(
            &mut socket,
            json!({"op":"open", "path":UNSUPPORTED, "revision":1, "text":DISK}),
        )
        .await;
        let refusal = until(&mut socket, ERROR).await;
        assert_eq!(refusal["path"], UNSUPPORTED);
        assert_eq!(refusal["code"], UNSUPPORTED_CODE);
        input(
            &mut socket,
            json!({"op":"open", "path":SOURCE, "revision":1, "text":DISK}),
        )
        .await;
        assert_eq!(until(&mut socket, ACK).await["revision"], 1);
    });
}

#[test_case((); "intel_query_beside_changes")]
fn intel_a_query_never_holds_up_the_changes_of_its_connection(_: ()) {
    let fixture = fixture();
    crawled(&fixture);
    let ticket = fixture.ticket(INTEL);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (mut socket, ready) = runtime.block_on(async {
        let (mut socket, ready) = connected(&fixture, &ticket).await;
        input(
            &mut socket,
            json!({"op":"open", "path":SOURCE, "revision":1, "text":DRAFT}),
        )
        .await;
        assert_eq!(until(&mut socket, ACK).await["revision"], 1);
        (socket, ready)
    });
    let query = format!(
        "intel/references?path={SOURCE}&line=0&character=4&includeDeclaration=true&connection={}",
        ready["connection"].as_str().unwrap()
    );
    thread::scope(|scope| {
        let replies = scope.spawn(|| {
            (0..CONCURRENT_QUERIES)
                .map(|_| fixture.json(&query)["revision"].as_u64().unwrap())
                .collect::<Vec<u64>>()
        });
        runtime.block_on(async {
            for revision in 2..=LAST_REVISION {
                input(
                    &mut socket,
                    json!({"op":"change", "path":SOURCE, "baseRevision":revision - 1, "revision":revision, "text":format!("{DRAFT}// {revision}\n")}),
                )
                .await;
            }
            for revision in 2..=LAST_REVISION {
                assert_eq!(until(&mut socket, ACK).await["revision"], revision);
            }
        });
        let replies = replies.join().unwrap();
        assert!(
            replies
                .iter()
                .all(|revision| (1..=LAST_REVISION).contains(revision)),
            "{replies:?}"
        );
    });
}
