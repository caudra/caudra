//! `_caudra/session/observe`: a read-only view of a running or stored session.

use std::path::Path;

use caudra_agent::StoredSession;
use caudra_providers::Message;
use caudra_storage::StateDir;
use caudra_storage::id::SessionRef;
use caudra_storage::sessions::{SessionLease, StoredOpenRun};
use serde_json::{Value, json};

use super::methods::{SESSION_CLOSE, SESSION_PROMPT, SESSION_RENAME, SESSION_SET_CONFIG_OPTION};
use super::{Client, Host, REQUEST_PERMISSION, Reply, isolated, lease_is_free, prompt_params};
use crate::errors::{OBSERVING, PRIVATE_SESSION};
use crate::observe::SESSION_OBSERVE;
use crate::outbound::TURN_ENDED_METHOD;
use crate::test_support::{SELECTED_SPEC, history_items};

const PROJECT: &str = "observed";
const PROMPT: &str = "rename foo to bar";
const REPLY: &str = "renamed";
const NEXT_PROMPT: &str = "and baz to qux";
const NEXT_REPLY: &str = "renamed again";
const TOOL_ID: &str = "call-1";
const ALLOW_ONCE: &str = "allow_once";
const TITLE: &str = "Watched";
const MODE_CONFIG: &str = "mode";
const PLAN_MODE: &str = "plan";
const REFUSED: &str = "an observer must be refused whatever would change the session";
const NEVER_ASKED: &str = "an observer must never be asked what a controller answers";
const NOT_STARTED: &str =
    "observing a stored session must neither start nor resume it, nor take its lease";

/// The texts of the message chunks among `frames`, in order.
fn said(frames: &[Value]) -> Vec<&str> {
    frames
        .iter()
        .filter_map(|frame| frame["params"]["update"]["content"]["text"].as_str())
        .collect()
}

fn observe(client: &mut Client, sid: &Value) -> Vec<Value> {
    let id = client.request(SESSION_OBSERVE, json!({ "sessionId": sid }));
    client.until_response(id)
}

/// A stored session a crash cut off mid-turn, which a load would resume.
fn crashed(cwd: &Path) -> Value {
    let mut stored = StoredSession::new(SELECTED_SPEC, cwd.to_str().unwrap());
    stored.replace_messages(history_items(&[Message::user(PROMPT.into())]));
    stored.meta.open_run = Some(StoredOpenRun::start(None, false, 0));
    stored.save(&StateDir::resolve().unwrap()).unwrap();
    json!(SessionRef::from(stored.id).to_string())
}

/// An observer is replayed the running session, follows its turns live without being asked
/// anything, is refused every change, and a close only stops it observing.
#[test]
fn an_observer_follows_a_running_session_and_is_refused_every_change() {
    isolated(|| {
        let host = Host::start();
        let mut prompter = host.connect();
        let (cwd, script) = prompter.project(PROJECT);
        let (sid, _) = prompter.open(&cwd);
        script.reply(Reply::Text(REPLY));
        let id = prompter.prompt(&sid, PROMPT);
        prompter.until_response(id);

        let mut observer = host.connect();
        let replayed = observe(&mut observer, &sid);
        let refusals: Vec<Value> = [
            (SESSION_PROMPT, prompt_params(&sid, NEXT_PROMPT)),
            (
                SESSION_SET_CONFIG_OPTION,
                json!({ "sessionId": sid, "configId": MODE_CONFIG, "value": PLAN_MODE }),
            ),
            (SESSION_RENAME, json!({ "sessionId": sid, "title": TITLE })),
        ]
        .into_iter()
        .map(|(method, params)| {
            let id = observer.request(method, params);
            observer.response(id)
        })
        .collect();
        script.reply(Reply::Tool { id: TOOL_ID });
        script.reply(Reply::Text(NEXT_REPLY));
        let id = prompter.prompt(&sid, NEXT_PROMPT);
        prompter.turn(id, ALLOW_ONCE);
        let watched = observer.until(|frame| frame["method"] == TURN_ENDED_METHOD);
        let closing = observer.request(SESSION_CLOSE, json!({ "sessionId": sid }));
        let closed = observer.response(closing);

        let answer = &replayed.last().unwrap()["result"];
        assert_eq!(answer["live"], true, "{answer}");
        assert_eq!(said(&replayed), [PROMPT, REPLY]);
        for refusal in &refusals {
            assert_eq!(
                refusal["error"]["message"], OBSERVING,
                "{REFUSED}: {refusal}"
            );
        }
        assert!(
            watched
                .iter()
                .all(|frame| frame["method"] != REQUEST_PERMISSION),
            "{NEVER_ASKED}"
        );
        assert_eq!(said(&watched), [NEXT_PROMPT, NEXT_REPLY]);
        assert!(closed.get("error").is_none(), "{closed}");
        host.shutdown();
    });
}

/// Observing a session a crash cut off reads it from storage: it does not resume the cut-off
/// turn, start the session, or hold its lease.
#[test]
fn observing_a_stored_session_reads_it_without_starting_it() {
    isolated(|| {
        let host = Host::start();
        let mut observer = host.connect();
        let (cwd, script) = observer.project(PROJECT);
        let sid = crashed(&cwd);

        let replayed = observe(&mut observer, &sid);

        let answer = &replayed.last().unwrap()["result"];
        assert_eq!(answer["live"], false, "{answer}");
        assert_eq!(said(&replayed), [PROMPT]);
        assert!(
            script.sent.try_iter().next().is_none() && lease_is_free(&sid),
            "{NOT_STARTED}"
        );
        host.shutdown();
    });
}

/// A session another process runs private is refused with why, never shown.
#[test]
fn observing_a_private_session_is_refused_with_why() {
    isolated(|| {
        let host = Host::start();
        let mut observer = host.connect();
        let (cwd, _script) = observer.project(PROJECT);
        let sid = crashed(&cwd);
        let id = sid.as_str().unwrap().parse().unwrap();
        let lease = SessionLease::acquire(&StateDir::resolve().unwrap(), id).unwrap();
        lease.set_private(true).unwrap();

        let refused = observe(&mut observer, &sid).pop().unwrap();

        assert_eq!(refused["error"]["message"], PRIVATE_SESSION, "{refused}");
        host.shutdown();
    });
}
