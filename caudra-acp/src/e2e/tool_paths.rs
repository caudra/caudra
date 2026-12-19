//! A session works in its own directory, whatever directory the process
//! serving it runs from: its writes land there, and every account of a call
//! names the path from there.

use std::env;
use std::fs;
use std::sync::Arc;

use caudra_providers::ContentBlock;
use caudra_workcell::WorkcellHost;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Client, Host, Reply, is_response, isolated, methods, params, update_kind, updates};
use crate::AcpParams;
use crate::commands::CD_COMMAND;
use crate::server::CONNECTION_BUDGET_BYTES;
use crate::structured::CAPABILITY;
use crate::test_support::SELECTED_SPEC;
use crate::translate::META_NAMESPACE;

const PROJECT: &str = "elsewhere";
const PROMPT: &str = "write the notes";
const REPLY: &str = "written";
const CALL_ID: &str = "write-1";
const WRITTEN: &str = "notes/today.txt";
const CONTENT: &str = "ship it\n";
const WRITE_REPORT: &str = "wrote 1 line to notes/today.txt";
const ALLOW_ONCE: &str = "allow_once";
const PATCH_CALL_ID: &str = "patch-1";
const PATCHED: &str = "ship it today\n";
const PATCH: &str = "*** Begin Patch\n*** Update File: notes/today.txt\n@@\n-ship it\n+ship it today\n*** End Patch";
/// The record's flag, which only a structured client is sent.
const APPLIED_KEY: &str = "\"applied\"";
const PATCH_APPLIED: &str = "/Patch/applied";
const COMPLETED: &str = "completed";
const EXPECT_LANDED: &str = "a structured client holds the patch's record, which says it landed";
const EXPECT_PATCH_UPDATE: &str = "a structured client is sent an update of the patch";
const EXPECT_NO_RECORD: &str = "a plain client is sent no record, so never the flag";
const NESTED: &str = "nested";
const END_TURN: &str = "end_turn";

/// [`params`] whose sessions run Workcell's own tools in their directory, as
/// `caudra acp` builds them.
fn with_workcell_tools(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let runtime = resolve(cwd.clone())?;
        WorkcellHost::new(&cwd)
            .map_err(|error| error.to_string())?
            .register(&runtime.registry)
            .map_err(|error| error.to_string())?;
        Ok(runtime)
    });
    params
}

/// A `file_write` with a relative path, in a session whose directory is not
/// the one the process runs from, writes under the session's directory. The
/// call's title, its `rawOutput`, and the result the model reads all name
/// the file from there.
#[test]
fn a_relative_write_lands_in_the_sessions_directory_and_is_named_from_there() {
    isolated(|| {
        let launch = TempDir::new().unwrap();
        env::set_current_dir(launch.path()).unwrap();
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            with_workcell_tools(params(SELECTED_SPEC, models))
        });
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        script.reply(Reply::FileWrite {
            id: CALL_ID,
            path: WRITTEN,
            content: CONTENT,
        });
        script.reply(Reply::Text(REPLY));

        let id = client.prompt(&sid, PROMPT);
        let frames = client.turn(id, ALLOW_ONCE);
        let sent = script.last_sent();
        host.shutdown();

        let calls: Vec<&Value> = frames
            .iter()
            .filter(|frame| {
                matches!(
                    update_kind(frame),
                    Some(updates::TOOL_CALL | updates::TOOL_CALL_UPDATE)
                ) && frame["params"]["update"]["toolCallId"] == CALL_ID
            })
            .map(|frame| &frame["params"]["update"])
            .collect();
        let results: Vec<&str> = sent
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == CALL_ID => Some(content.as_str()),
                _ => None,
            })
            .collect();
        let titles: Vec<&Value> = calls
            .iter()
            .filter_map(|update| update.get("title"))
            .collect();
        let raw_outputs: Vec<&Value> = calls
            .iter()
            .filter_map(|update| update.get("rawOutput"))
            .collect();
        assert_eq!(fs::read_to_string(cwd.join(WRITTEN)).unwrap(), CONTENT);
        assert!(!launch.path().join(WRITTEN).exists());
        assert!(!titles.is_empty(), "{calls:#?}");
        assert!(titles.iter().all(|title| *title == WRITTEN), "{calls:#?}");
        assert_eq!(raw_outputs, [WRITE_REPORT], "{calls:#?}");
        assert_eq!(results, [WRITE_REPORT]);
    });
}

/// Whether the next commands `client` is offered include `/cd`.
fn offers_cd(client: &Client) -> bool {
    let frames = client.until(|frame| update_kind(frame) == Some(updates::AVAILABLE_COMMANDS));
    frames.last().unwrap()["params"]["update"]["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .any(|command| command["name"] == CD_COMMAND)
}

fn is_boundary(frame: &Value) -> bool {
    frame["method"] == methods::SESSION_BOUNDARY
}

/// A structured client's `/cd` moves the session in place: the boundary names the new
/// directory, and once the client loads the session again a relative write lands there. A
/// plain client of the session is never offered `/cd`.
#[test]
fn cd_moves_the_session_and_its_relative_writes_for_a_structured_client() {
    isolated(|| {
        let structured = json!({"_meta": {CAPABILITY: 1}});
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            with_workcell_tools(params(SELECTED_SPEC, models))
        });
        let mut client = host.connect_as(&structured);
        let mut plain = host.connect();
        let mut watcher = host.connect_as(&structured);
        let (cwd, script) = client.project(PROJECT);
        fs::create_dir(cwd.join(NESTED)).unwrap();
        let nested = cwd.join(NESTED).canonicalize().unwrap();
        let (sid, _) = client.open(&cwd);
        plain.load(&sid, &cwd);
        watcher.load(&sid, &cwd);
        let plain_offered = offers_cd(&plain);
        let watcher_offered = offers_cd(&watcher);

        let id = client.prompt(&sid, &format!("/{CD_COMMAND} {NESTED}"));
        let mut frames = client.until_response(id);
        if !frames.iter().any(is_boundary) {
            frames.extend(client.until(is_boundary));
        }
        client.load(&sid, &nested);
        script.reply(Reply::FileWrite {
            id: CALL_ID,
            path: WRITTEN,
            content: CONTENT,
        });
        script.reply(Reply::Text(REPLY));
        let written = client.prompt(&sid, PROMPT);
        client.turn(written, ALLOW_ONCE);
        host.shutdown();

        assert!(!plain_offered);
        assert!(watcher_offered);
        let answer = frames.iter().find(|frame| is_response(frame, id)).unwrap();
        assert_eq!(answer["result"]["stopReason"], END_TURN, "{answer}");
        let boundary = frames.iter().find(|frame| is_boundary(frame)).unwrap();
        assert_eq!(boundary["params"]["cwd"], json!(nested), "{boundary}");
        assert_eq!(fs::read_to_string(nested.join(WRITTEN)).unwrap(), CONTENT);
        assert!(!cwd.join(WRITTEN).exists());
    });
}

fn is_patch_done(frame: &Value) -> bool {
    let update = &frame["params"]["update"];
    update["toolCallId"] == PATCH_CALL_ID && update["status"] == COMPLETED
}

fn replied(frame: &Value) -> bool {
    update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)
        && frame["params"]["update"]["content"]["text"] == REPLY
}

/// The record of the patch in the last update `frames` hold of it.
fn patch_output(frames: &[Value]) -> Value {
    frames
        .iter()
        .map(|frame| &frame["params"]["update"])
        .rfind(|update| update["toolCallId"] == PATCH_CALL_ID)
        .map(|update| update["_meta"][META_NAMESPACE]["output"].clone())
        .expect(EXPECT_PATCH_UPDATE)
}

/// A structured client reads that a patch landed from its record, live and
/// again when it loads the session. A plain client on the same session, live
/// or loading, is sent no frame that carries the flag.
#[test]
fn a_structured_client_reads_that_a_patch_landed_and_a_plain_one_never_sees_the_flag() {
    isolated(|| {
        let structured = json!({"_meta": {CAPABILITY: 1}});
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            with_workcell_tools(params(SELECTED_SPEC, models))
        });
        let mut client = host.connect_as(&structured);
        let mut plain = host.connect();
        let (cwd, script) = client.project(PROJECT);
        fs::create_dir_all(cwd.join(WRITTEN).parent().unwrap()).unwrap();
        fs::write(cwd.join(WRITTEN), CONTENT).unwrap();
        let (sid, _) = client.open(&cwd);
        let mut plain_frames = plain.load(&sid, &cwd);
        script.reply(Reply::FilePatch {
            id: PATCH_CALL_ID,
            patch: PATCH,
        });
        script.reply(Reply::Text(REPLY));

        let id = client.prompt(&sid, PROMPT);
        let live = client.turn(id, ALLOW_ONCE);
        plain_frames.extend(plain.until(replied));
        let loaded = host.connect_as(&structured).load(&sid, &cwd);
        plain_frames.extend(host.connect().load(&sid, &cwd));
        host.shutdown();

        assert_eq!(fs::read_to_string(cwd.join(WRITTEN)).unwrap(), PATCHED);
        for frames in [live, loaded] {
            let output = patch_output(&frames);
            assert_eq!(
                output.pointer(PATCH_APPLIED),
                Some(&json!(true)),
                "{EXPECT_LANDED}: {output}"
            );
        }
        assert!(plain_frames.iter().any(is_patch_done), "{EXPECT_NO_RECORD}");
        assert!(
            plain_frames
                .iter()
                .all(|frame| !frame.to_string().contains(APPLIED_KEY)),
            "{EXPECT_NO_RECORD}"
        );
    });
}
