use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use test_case::test_case;

use super::{
    CONNECTION_BUDGET_BYTES, Client, Host, Reply, SELECTED_SPEC, delegating, is_response, isolated,
    methods, params,
};
use crate::child_work::{
    CLIENT_CHILD_SESSIONS, CLIENT_CHILD_WORK, META_CHILD_SESSIONS, SUBAGENT_CANCEL,
    SUBAGENT_FINISHED, SUBAGENT_SPAWNED,
};
use crate::structured::CAPABILITY;

const PROJECT: &str = "child-session-reconciliation";
const PROMPT: &str = "Run both investigations.";
const FIRST_CALL: &str = "first-child";
const SECOND_CALL: &str = "second-child";
const CHILD_TOOL_CALL: &str = "child-read";
const ALLOW_ONCE: &str = "allow_once";
const REQUEST_PERMISSION: &str = "session/request_permission";
const USER_CHUNK: &str = "user_message_chunk";
const TOOL_UPDATE: &str = "tool_call_update";
const COMPLETED: &str = "completed";
const FIRST_PREFIX: &str = "First investigation: ";
const SECOND_PREFIX: &str = "Second investigation: ";
const SUFFIX: &str = "finished.";
const GUIDANCE: &str = "Check the final assumption too.";
const GUIDED: &str = "The final assumption is checked.";
const PARENT_DONE: &str = "Both investigations settled.";
const SAVED_EVENT: &str = "task_transcript_saved";
const UPDATE_METHOD: &str = "session/update";
const TEXT_CHUNK: &str = "agent_message_chunk";
const FROM_END: &str = "end";
const CAPTURE_ENV: &str = "CAUDRA_R7_CAPTURE";
const SESSIONS_CAPTURE: &str = "transcript.jsonl";
const VENDOR_CAPTURE: &str = "transcript-vendor.jsonl";
const RELOAD_CAPTURE: &str = "reload.jsonl";
const CHILDREN: usize = 2;

fn page(client: &mut Client, sid: &Value, task: &Value, frames: &mut Vec<Value>) -> Value {
    let id = client.request(
        methods::TASK_TRANSCRIPT,
        json!({"sessionId": sid, "taskId": task, "from": FROM_END}),
    );
    let read = client.until_response(id);
    let page = read.iter().find(|frame| is_response(frame, id)).unwrap()["result"].clone();
    frames.extend(read);
    page
}

fn child_texts(frames: &[Value], sid: &str) -> Vec<(String, String)> {
    frames
        .iter()
        .filter_map(|frame| {
            let params = &frame["params"];
            let update = &params["update"];
            (frame["method"] == UPDATE_METHOD
                && params["sessionId"] == sid
                && update["sessionUpdate"] == TEXT_CHUNK)
                .then(|| {
                    (
                        update["messageId"].as_str().unwrap().to_owned(),
                        update["content"]["text"].as_str().unwrap().to_owned(),
                    )
                })
        })
        .collect()
}

fn capture(name: &str, frames: &[Value]) {
    if let Some(directory) = env::var_os(CAPTURE_ENV) {
        fs::create_dir_all(&directory).unwrap();
        let text: String = frames
            .iter()
            .map(|frame| serde_json::to_string(frame).unwrap() + "\n")
            .collect();
        fs::write(Path::new(&directory).join(name), text).unwrap();
    }
}

#[test_case(true; "sessions")]
#[test_case(false; "vendor_unchanged")]
fn two_children_guide_stop_and_reload(sessions: bool) {
    isolated(|| {
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            delegating(params(SELECTED_SPEC, models))
        });
        let capabilities = json!({"_meta": {CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: sessions, CAPABILITY: 1}});
        let mut client = host.connect_through(|pipe| pipe);
        let initialized = client.initialize_as(&capabilities);
        assert_eq!(
            initialized["agentCapabilities"]["_meta"]["caudra"]
                .get(META_CHILD_SESSIONS)
                .and_then(Value::as_bool),
            sessions.then_some(true)
        );
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        let (first_release, first_wait) = flume::bounded(1);
        let (second_release, second_wait) = flume::bounded(1);
        script.reply(Reply::TwoTasks {
            first: FIRST_CALL,
            second: SECOND_CALL,
        });
        script.reply(Reply::HeldText {
            prefix: FIRST_PREFIX,
            suffix: SUFFIX,
            release: first_wait,
        });
        script.reply(Reply::HeldText {
            prefix: SECOND_PREFIX,
            suffix: SUFFIX,
            release: second_wait,
        });
        let prompt = client.prompt(&sid, PROMPT);
        for _ in 0..=CHILDREN {
            script.requested();
        }
        let mut frames = Vec::new();
        while frames
            .iter()
            .filter(|frame: &&Value| frame["method"] == SUBAGENT_SPAWNED)
            .count()
            < CHILDREN
        {
            frames.push(client.next());
        }
        if sessions {
            while frames
                .iter()
                .filter(|frame| {
                    frame["params"]["update"]["content"]["text"] == FIRST_PREFIX
                        || frame["params"]["update"]["content"]["text"] == SECOND_PREFIX
                })
                .count()
                < CHILDREN
            {
                frames.push(client.next());
            }
        }
        let spawned: Vec<_> = frames
            .iter()
            .filter(|frame| frame["method"] == SUBAGENT_SPAWNED)
            .map(|frame| frame["params"].clone())
            .collect();
        let guided_task = spawned[0]["subagentId"].clone();
        let stopped_task = spawned[1]["subagentId"].clone();
        let child_sid = format!(
            "{}/{}",
            sid.as_str().unwrap(),
            guided_task.as_str().unwrap()
        );
        let mut observer = host.connect_as(&capabilities);
        let mut reload = observer.load(&sid, &cwd);
        assert!(child_texts(&reload, &child_sid).is_empty());
        let mut first_page = page(&mut observer, &sid, &guided_task, &mut reload);
        if first_page["total"].as_u64() == Some(0) {
            reload.extend(observer.until(|frame| {
                frame["params"]["event"]["type"] == SAVED_EVENT
                    && frame["params"]["event"]["taskId"] == guided_task
            }));
            first_page = page(&mut observer, &sid, &guided_task, &mut reload);
        }
        assert!(first_page["total"].as_u64().unwrap() > 0);
        let guide = client.request(
            methods::TASK_GUIDE,
            json!({"sessionId": sid, "taskId": guided_task, "message": GUIDANCE}),
        );
        frames.extend(client.until_response(guide));
        let stop = client.request(
            SUBAGENT_CANCEL,
            json!({"sessionId": sid, "subagentId": stopped_task}),
        );
        frames.extend(client.until_response(stop));
        script.reply(Reply::Tool {
            id: CHILD_TOOL_CALL,
        });
        script.reply(Reply::Text(GUIDED));
        script.reply(Reply::Text(PARENT_DONE));
        let _ = first_release.send(());
        let _ = second_release.send(());
        frames.extend(client.turn(prompt, ALLOW_ONCE));
        let mut ended = HashSet::new();
        while ended.len() < CHILDREN {
            let frame = observer.next();
            if frame["method"] == SUBAGENT_FINISHED {
                ended.insert(frame["params"]["subagentId"].as_str().unwrap().to_owned());
            }
            reload.push(frame);
        }
        let final_page = page(&mut client, &sid, &guided_task, &mut frames);
        let reloaded_page = page(&mut observer, &sid, &guided_task, &mut reload);
        let stopped_page = page(&mut client, &sid, &stopped_task, &mut frames);
        let stopped_reload = page(&mut observer, &sid, &stopped_task, &mut reload);
        if sessions {
            assert_eq!(spawned[0]["childSessionId"], child_sid);
            assert!(
                spawned
                    .iter()
                    .all(|child| child["parentToolCallId"].is_string())
            );
            assert_eq!(first_page["stableIds"], true);
            assert_eq!(final_page["stableIds"], true);
            assert_eq!(final_page["finished"], true);
            assert_eq!(final_page["snapshotId"], first_page["snapshotId"]);
            assert_eq!(final_page["updates"], reloaded_page["updates"]);
            assert_eq!(stopped_page["updates"], stopped_reload["updates"]);
            assert_eq!(stopped_page["finished"], true);
            let live = child_texts(&frames, &child_sid);
            let late = child_texts(&reload, &child_sid);
            assert!(live.iter().any(|(_, text)| text == GUIDED));
            assert!(
                frames
                    .iter()
                    .any(|frame| frame["params"]["sessionId"] == child_sid
                        && frame["params"]["update"]["sessionUpdate"] == USER_CHUNK
                        && frame["params"]["update"]["content"]["text"] == GUIDANCE)
            );
            assert!(
                frames
                    .iter()
                    .any(|frame| frame["method"] == REQUEST_PERMISSION
                        && frame["params"]["sessionId"] == child_sid)
            );
            assert!(
                frames
                    .iter()
                    .any(|frame| frame["params"]["sessionId"] == child_sid
                        && frame["params"]["update"]["sessionUpdate"] == TOOL_UPDATE
                        && frame["params"]["update"]["toolCallId"] == CHILD_TOOL_CALL
                        && frame["params"]["update"]["_meta"]["caudra"]["output"].is_object())
            );
            assert_eq!(
                late.iter()
                    .map(|(_, text)| text.as_str())
                    .collect::<Vec<_>>(),
                [GUIDED]
            );
            let saved_ids: HashSet<_> = final_page["updates"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|update| update["messageId"].as_str())
                .collect();
            assert!(live.iter().all(|(id, _)| saved_ids.contains(id.as_str())));
            assert!(late.iter().all(|(id, _)| saved_ids.contains(id.as_str())));
            let saved_terminal = final_page["updates"]
                .as_array()
                .unwrap()
                .iter()
                .find(|update| {
                    update["toolCallId"] == CHILD_TOOL_CALL && update["status"] == COMPLETED
                })
                .unwrap();
            let delayed_terminal = reload
                .iter()
                .map(|frame| &frame["params"]["update"])
                .find(|update| {
                    update["toolCallId"] == CHILD_TOOL_CALL && update["status"] == COMPLETED
                })
                .unwrap();
            assert_eq!(saved_terminal["toolCallId"], delayed_terminal["toolCallId"]);
            assert_eq!(
                saved_terminal["_meta"]["caudra"]["output"],
                delayed_terminal["_meta"]["caudra"]["output"]
            );
            assert_eq!(
                saved_terminal["_meta"]["caudra"]["durationMs"],
                delayed_terminal["_meta"]["caudra"]["durationMs"]
            );
            capture(RELOAD_CAPTURE, &reload);
        } else {
            assert!(
                spawned
                    .iter()
                    .all(|child| child.get("childSessionId").is_none())
            );
            assert!(child_texts(&frames, &child_sid).is_empty());
            assert!(final_page.get("snapshotId").is_none());
        }
        capture(
            if sessions {
                SESSIONS_CAPTURE
            } else {
                VENDOR_CAPTURE
            },
            &frames,
        );
        host.shutdown();
    });
}
