//! What a space allows and what it has left to spend holds in a turn that is already running, in its
//! subagents, in a session that is resumed, and in every space inside it.

use std::collections::BTreeSet;
use std::fs;

use caudra_storage::usage_ledger::LedgerPurpose;
use serde_json::{Value, json};
use test_case::test_case;

use super::eventually;
use super::space_hub::{
    DONE, Hub, INNER, MODEL, OUTER, OWNER, REQUEST_TOKENS, Step, project_of, run,
};

const PROMPT: &str = "Look around.";
const NOTE: &str = "note.md";
const CONTENT: &str = "kept by the release";
const LIMITS: &str = "limits.toml";
const NO_LISTING: &str = "[tools]\nexcept = [\"file_glob\"]\n";
const BLOCKED: &str = "The space \\\"Caudra\\\" blocks the tool file_glob";
const WALLED: &str = "is not open to the agents of this space";
const PAUSED: &str = "is paused";
const RELEASE_PAUSED: &str = r#"The space "Release" is paused"#;
const SPENT: &str = "has spent its budget of 5 tokens a day";
const TASK: &str = "Survey";
const TASK_BLOCKED: &str = "The task \\\"Survey\\\" blocks the tool file_glob";
const TASK_SPENT: &str = "The task \\\"Survey\\\" has spent its budget";
const ASIDE: u64 = 20;
const TITLED: &str = "the session gets a title";

fn list() -> Step {
    Step::call("file_glob", json!({"pattern": "*"}))
}

impl Hub {
    fn user(&self, args: &[&str]) -> Step {
        Step::User(self.space(args))
    }

    fn spent(&self, space: &str) -> u64 {
        let database = self.database();
        let spaces = database.spaces();
        let space = spaces.tree().expect("spaces").find(space).expect(space);
        let every_day = 0..u32::MAX.into();
        spaces
            .spend(&[space].into(), every_day)
            .expect("spend")
            .tokens
    }

    /// What the requests of this machine were made for.
    fn purposes(&self) -> BTreeSet<String> {
        let buckets = self.database().usage_buckets(None).expect("ledger");
        buckets.into_iter().map(|bucket| bucket.purpose).collect()
    }
}

#[test]
fn a_change_reaches_the_turn_that_is_running() {
    let hub = Hub::start();
    let project = project_of(OWNER);
    let note = hub.folder(OWNER).join(NOTE);
    let limits = hub.home.0.path().join(LIMITS);
    fs::write(&note, CONTENT).expect("note");
    fs::write(&limits, NO_LISTING).expect("limits");
    let limits = limits.to_str().expect("UTF-8 path");
    let read = || Step::call("file_read", json!({"filePath": note}));

    run(&mut hub.space(&["share", "project", &project, INNER]));
    let (mut acp, session) = hub.open(INNER, MODEL);
    hub.model.play([
        read(),
        hub.user(&["share", "project", &project, INNER, "--stop"]),
        read(),
        list(),
        hub.user(&["set", OUTER, "--limits", limits]),
        list(),
        Step::call("task", json!({"description": PROMPT, "prompt": PROMPT})),
        list(),
    ]);
    acp.prompt(&session, PROMPT);
    let answers = hub.model.answers();
    let [shared, unshared, listed, blocked, subagent] = answers.as_slice() else {
        panic!("{answers:#?}");
    };
    assert!(shared.contains(CONTENT), "{shared}");
    assert!(unshared.contains(WALLED), "{unshared}");
    assert!(!listed.contains(BLOCKED), "{listed}");
    assert!(blocked.contains(BLOCKED), "{blocked}");
    assert!(subagent.contains(DONE), "{subagent}");
    let requests = hub.model.requests();
    let [.., subagents, _] = requests.as_slice() else {
        panic!("{requests:#?}");
    };
    assert!(subagents.contains(BLOCKED), "{subagents}");

    hub.model.play([hub.user(&["pause", OUTER]), list()]);
    let ended = acp.turn(&session, PROMPT);
    assert!(ended.to_string().contains(PAUSED), "{ended}");
    assert_eq!(hub.model.requests().len(), 1);
}

#[test]
fn limits_hold_in_a_resumed_session_and_in_a_headless_run() {
    let hub = Hub::start();
    let folder = hub.folder(INNER);
    let (mut acp, session) = hub.open(INNER, MODEL);
    acp.prompt(&session, PROMPT);
    acp.close(&session);
    let limits = hub.home.0.path().join(LIMITS);
    fs::write(&limits, NO_LISTING).expect("limits");
    run(&mut hub.space(&[
        "set",
        OUTER,
        "--limits",
        limits.to_str().expect("UTF-8 path"),
    ]));
    let blocked = || {
        let answers = hub.model.answers();
        assert!(answers[0].contains(BLOCKED), "{answers:#?}");
    };

    let loaded = acp.load(&folder, &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    hub.model.play([list()]);
    acp.prompt(&session, PROMPT);
    blocked();
    assert_eq!(hub.model.requests()[0].matches(PROMPT).count(), 2);

    hub.model.play([list()]);
    let mut headless = hub.home.caudra(&["--print", "--prompt", PROMPT]);
    run(headless.current_dir(&folder));
    blocked();
}

/// Nothing goes on with the turn of a run that has ended, so it only says why it ended.
#[test_case("text"; "text")]
#[test_case("json"; "json")]
#[test_case("stream-json"; "stream_json")]
fn a_run_its_space_refuses_fails_like_any_other(format: &str) {
    let hub = Hub::start();
    run(&mut hub.space(&["pause", OWNER]));
    let command = ["--print", "--output-format", format, "--prompt", PROMPT];
    let mut headless = hub.home.caudra(&command);
    let output = headless.current_dir(hub.folder(OWNER)).output();
    let output = output.expect("caudra runs");
    let told = String::from_utf8(output.stdout).expect("UTF-8");
    let last = told.lines().last().unwrap_or_default();
    let result = serde_json::from_str::<Value>(last)
        .map_or_else(|_| json!(last), |result| result["result"].clone());

    assert_eq!(
        (output.status.code(), result),
        (Some(1), json!(RELEASE_PAUSED)),
        "{told}"
    );
    assert!(hub.model.requests().is_empty());
}

/// A task answers to the limits of the call that started it, and the session goes on without them.
#[test]
fn a_task_ends_with_a_budget_of_its_own() {
    let hub = Hub::start();
    let (mut acp, session) = hub.open(INNER, MODEL);
    hub.model.play([
        Step::call(
            "task",
            json!({"description": TASK, "prompt": PROMPT, "limits": {
                "tools": {"except": ["file_glob"]},
                "budget": {"tokens": REQUEST_TOKENS + 1, "per": "day"},
            }}),
        ),
        list(),
        list(),
        list(),
    ]);
    acp.prompt(&session, PROMPT);

    let requests = hub.model.requests();
    let [_, _, subagent, _, _] = requests.as_slice() else {
        panic!("{requests:#?}");
    };
    assert!(subagent.contains(TASK_BLOCKED), "{subagent}");
    let answers = hub.model.answers();
    let [ended, listed] = answers.as_slice() else {
        panic!("{answers:#?}");
    };
    assert!(ended.contains(TASK_SPENT), "{ended}");
    assert!(!listed.contains("blocks"), "{listed}");
}

/// A title, a compaction, a side question and a subagent are paid like the turn itself, once each.
#[test]
fn a_space_pays_for_every_request_of_its_sessions() {
    let hub = Hub::that_titles();
    let (mut acp, session) = hub.open(INNER, MODEL);
    acp.prompt(&session, PROMPT);
    eventually(TITLED, || {
        hub.purposes().contains(LedgerPurpose::Title.storage_name())
    });
    let mut asked = hub.model.requests().len();
    hub.model.play([Step::call(
        "task",
        json!({"description": PROMPT, "prompt": PROMPT}),
    )]);
    acp.prompt(&session, PROMPT);
    acp.send(
        ASIDE,
        "_caudra/btw/ask",
        json!({"sessionId": session, "question": PROMPT}),
    );
    acp.until(|frame, _| frame["method"] == "_caudra/btw/ended");
    acp.prompt(&session, "/compact");
    asked += hub.model.requests().len();

    let expected = asked as u64 * REQUEST_TOKENS;
    let mut spent = 0;
    eventually("everything is paid", || {
        spent = hub.spent(INNER);
        spent == expected
    });
    let purposes = [
        LedgerPurpose::Btw,
        LedgerPurpose::Chat,
        LedgerPurpose::Compaction,
        LedgerPurpose::Extract,
        LedgerPurpose::Title,
    ];
    assert_eq!(
        hub.purposes(),
        purposes
            .map(|purpose| purpose.storage_name().to_owned())
            .into()
    );
    assert_eq!([OUTER, OWNER].map(|space| hub.spent(space)), [0, 0]);

    run(&mut hub.space(&["set", OUTER, "--budget", "5 tokens/day"]));
    hub.model.play([]);
    let ended: Value = acp.turn(&session, PROMPT);
    assert!(ended.to_string().contains(SPENT), "{ended}");
    assert!(hub.model.requests().is_empty());
}
