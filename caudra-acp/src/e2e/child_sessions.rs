use std::collections::HashSet;
use std::env;
use std::fs;
use std::mem;
use std::path::Path;

use serde_json::{Value, json};
use test_case::test_case;

use super::{
    CONNECTION_BUDGET_BYTES, Client, Host, Reply, SELECTED_SPEC, delegating, is_response, isolated,
    methods, params, updates,
};
use crate::child_work::{
    CLIENT_CHILD_SESSIONS, CLIENT_CHILD_WORK, META_CHILD_SESSIONS, SUBAGENT_CANCEL,
    SUBAGENT_FINISHED, SUBAGENT_SPAWNED,
};
use crate::observe::SESSION_OBSERVE;
use crate::outbound::{CANCEL_REQUEST_METHOD, REQUEST_RESOLVED_METHOD, TURN_ENDED_METHOD};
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
const RELOAD_CAPTURE: &str = "reload.jsonl";
const CHILDREN: usize = 2;
const VIEWS_PROJECT: &str = "child-ask-views";
const TASK_CALL: &str = "delegating-call";
const CHILD_DONE: &str = "Read it.";
const IDLE: &str = "idle";
const ASKED_ONCE: &str = "every view is asked the child's request once";
const ONE_REQUEST_ID: &str = "every form of the request shares one id";
const RAN_ONCE: &str = "the engine takes one answer, whichever view gives it";
const NEVER_ASKED: &str = "an observer is never asked";

/// The view of child work the client that answers reads.
#[derive(Debug, PartialEq)]
enum Answering {
    Sessions,
    Standard,
    Projected,
    LateProjected,
}

fn is_ask(frame: &Value) -> bool {
    frame["method"] == REQUEST_PERMISSION
}

/// Every frame up to the first ask, `seen` first.
fn until_asked(client: &Client, mut seen: Vec<Value>) -> Vec<Value> {
    if !seen.iter().any(is_ask) {
        seen.extend(client.until(is_ask));
    }
    seen
}

/// The session and call the one ask among `frames` is on, and its id.
fn asked_on(frames: &[Value]) -> ((Value, Value), Value) {
    let asked: Vec<&Value> = frames.iter().filter(|frame| is_ask(frame)).collect();
    let [asked] = asked.as_slice() else {
        panic!("{ASKED_ONCE}: {asked:#?}");
    };
    let params = &asked["params"];
    (
        (
            params["sessionId"].clone(),
            params["toolCall"]["toolCallId"].clone(),
        ),
        asked["id"].clone(),
    )
}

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

#[test]
fn two_children_guide_stop_and_reload() {
    isolated(|| {
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            delegating(params(SELECTED_SPEC, models))
        });
        let capabilities =
            json!({"_meta": {CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true, CAPABILITY: 1}});
        let mut client = host.connect_through(|pipe| pipe);
        let initialized = client.initialize_as(&capabilities);
        assert_eq!(
            initialized["agentCapabilities"]["_meta"]["caudra"]
                .get(META_CHILD_SESSIONS)
                .and_then(Value::as_bool),
            Some(true)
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
        let terminal = |update: &&Value| {
            update["toolCallId"] == CHILD_TOOL_CALL && update["status"] == COMPLETED
        };
        let saved: Vec<&Value> = final_page["updates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(terminal)
            .collect();
        let delayed: Vec<&Value> = reload
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(terminal)
            .collect();
        let ([saved_terminal], [delayed_terminal]) = (saved.as_slice(), delayed.as_slice()) else {
            panic!("one terminal update each: {saved:?} {delayed:?}");
        };
        assert_eq!(
            saved_terminal["_meta"]["caudra"]["output"],
            delayed_terminal["_meta"]["caudra"]["output"]
        );
        assert_eq!(
            saved_terminal["_meta"]["caudra"]["durationMs"],
            delayed_terminal["_meta"]["caudra"]["durationMs"]
        );
        capture(RELOAD_CAPTURE, &reload);
        capture(SESSIONS_CAPTURE, &frames);
        host.shutdown();
    });
}

/// Clients that each `initialize` for another view of child work share one session: child
/// sessions, ACP's subagent sessions, the child's calls on the parent, and those calls for a
/// client loading after the child's call started. Each is asked the child's request under one
/// id on a call it was shown: the child's call is not started while it waits to be allowed,
/// so a client reading the parent's transcript is asked on the call that delegated it. An
/// observer is asked nothing, and the first answer from any view is the one the engine
/// takes, every other copy withdrawn as its client reads it.
#[test_case(Answering::Sessions ; "answered_on_the_child_session")]
#[test_case(Answering::Standard ; "answered_on_the_standard_child_session")]
#[test_case(Answering::Projected ; "answered_on_the_parents_transcript")]
#[test_case(Answering::LateProjected ; "answered_after_loading_late")]
fn a_childs_request_is_asked_in_every_view_and_answered_once(answering: Answering) {
    isolated(|| {
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            delegating(params(SELECTED_SPEC, models))
        });
        let mut sessions = host.connect_as(
            &json!({"_meta": {CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true, CAPABILITY: 1}}),
        );
        let (cwd, script) = sessions.project(VIEWS_PROJECT);
        let (sid, _) = sessions.open(&cwd);
        let mut standard = host.connect_as(&json!({"subagents": {}}));
        standard.load(&sid, &cwd);
        let mut early = host.connect();
        early.load(&sid, &cwd);
        let mut observer = host.connect();
        let observing = observer.request(SESSION_OBSERVE, json!({"sessionId": sid}));
        observer.until_response(observing);
        script.reply(Reply::Task { id: TASK_CALL });
        script.reply(Reply::Tool {
            id: CHILD_TOOL_CALL,
        });
        script.reply(Reply::Text(CHILD_DONE));
        script.reply(Reply::Text(PARENT_DONE));
        let prompt = sessions.prompt(&sid, PROMPT);
        let opened = until_asked(&sessions, Vec::new());
        let task = opened
            .iter()
            .find(|frame| frame["method"] == SUBAGENT_SPAWNED)
            .map(|frame| frame["params"]["subagentId"].as_str().unwrap().to_owned())
            .unwrap();
        let mut late = host.connect();
        let loaded = late.load(&sid, &cwd);
        let child_sid = json!(format!("{}/{task}", sid.as_str().unwrap()));
        let mut clients = [
            (
                Answering::Sessions,
                &mut sessions,
                opened,
                (child_sid.clone(), json!(CHILD_TOOL_CALL)),
            ),
            (
                Answering::Standard,
                &mut standard,
                Vec::new(),
                (child_sid.clone(), json!(CHILD_TOOL_CALL)),
            ),
            (
                Answering::Projected,
                &mut early,
                Vec::new(),
                (sid.clone(), json!(TASK_CALL)),
            ),
            (
                Answering::LateProjected,
                &mut late,
                loaded,
                (sid.clone(), json!(TASK_CALL)),
            ),
        ];
        let mut ids = HashSet::new();
        for (_, client, seen, shown) in &mut clients {
            *seen = until_asked(client, mem::take(seen));
            let (asked, id) = asked_on(seen);
            assert_eq!(&asked, shown, "{seen:#?}");
            ids.insert(id);
        }
        let [id] = ids.iter().collect::<Vec<_>>()[..] else {
            panic!("{ONE_REQUEST_ID}: {ids:?}");
        };
        let id = id.clone();
        let answer = |client: &mut Client, seen: &[Value]| {
            let ask = seen.iter().find(|frame| is_ask(frame)).unwrap();
            client.answer(ask, ALLOW_ONCE);
        };

        for (view, client, seen, _) in &mut clients {
            if *view == answering {
                answer(client, seen);
            }
        }
        for (view, client, seen, _) in &mut clients {
            if *view == answering {
                continue;
            }
            let withdrawn = if *view == Answering::Standard {
                CANCEL_REQUEST_METHOD
            } else {
                REQUEST_RESOLVED_METHOD
            };
            let dismissed = client.until(|frame| {
                frame["params"]["requestId"] == id
                    && (frame["method"] == CANCEL_REQUEST_METHOD
                        || frame["method"] == REQUEST_RESOLVED_METHOD)
            });
            assert_eq!(dismissed.last().unwrap()["method"], withdrawn, "{view:?}");
            answer(client, seen);
            seen.extend(dismissed);
        }
        let mut turn = mem::take(&mut clients[0].2);
        let mut heard = mem::take(&mut clients[1].2);
        drop(clients);
        turn.extend(sessions.until_response(prompt));
        heard.extend(standard.until(|frame| {
            frame["params"]["sessionId"] == sid
                && frame["params"]["update"]["sessionUpdate"] == updates::SUBAGENT
                && frame["params"]["update"]["state"]["state"] == IDLE
        }));
        let watched = observer.until(|frame| frame["method"] == TURN_ENDED_METHOD);

        let completed = turn
            .iter()
            .filter(|frame| {
                let update = &frame["params"]["update"];
                frame["params"]["sessionId"] == child_sid
                    && update["toolCallId"] == CHILD_TOOL_CALL
                    && update["status"] == COMPLETED
            })
            .count();
        assert_eq!(completed, 1, "{RAN_ONCE}: {turn:#?}");
        assert!(turn.last().unwrap()["error"].is_null(), "{turn:#?}");
        assert!(
            heard
                .iter()
                .all(|frame| frame["method"] != REQUEST_RESOLVED_METHOD),
            "{heard:#?}"
        );
        assert!(!watched.iter().any(is_ask), "{NEVER_ASKED}");
        host.shutdown();
    });
}
