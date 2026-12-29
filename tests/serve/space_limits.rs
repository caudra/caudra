//! What a space allows and what it has left to spend holds in a turn that is already running, in its
//! subagents, in a session that is resumed, and in every space inside it.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use caudra_config::CODE_TOOL_NAME;
use caudra_config::limits::{LimitPart, ModelUse};
use caudra_storage::spaces::limits::READ_ONLY_COMMANDS;
use caudra_storage::usage_ledger::LedgerPurpose;
use http::Method;
use serde_json::{Value, json};
use test_case::test_case;

use super::space_hub::{
    DONE, EMBEDDER, GENERAL, Hub, INNER, JUDGE, MODEL, OUTER, OWNER, REQUEST_TOKENS, SIBLING, Step,
    VECTOR, VERDICT, project_of, run,
};
use super::spaces::{CODE_FIELD, returned, snippet, write_app};
use super::{CONFIG_HOME, NAMESPACE, eventually};

const PROMPT: &str = "Look around.";
const NOTE: &str = "note.md";
const NEW_FOLDER: &str = "fresh";
const CONTENT: &str = "kept by the release";
const NO_LISTING: &str = "[tools]\nexcept = [\"file_glob\"]\n";
const NO_SHELL: &str = "[tools]\nexcept = [\"shell\"]\n";
const BLOCKED: &str = "The space \\\"Caudra\\\" blocks the tool file_glob";
pub(super) const ONLY_READING: &str = "read_only_commands = true\n";
const NOT_READING: &str = "allows only commands that read";
pub(super) const ONLY_IN_PROJECTS: &str = "changes_only_in_projects = true\n";
pub(super) const OUTSIDE: &str = "lets agents change files only in the projects of their space";
const STATUS: &str = "git status --short";
const READS: &str =
    "git log -S needle; git remote -v; tree -L 1; wc -c note.md && git status --short";
const GIT_SETTINGS: &str = "No tool changes git's global settings";
const SETTINGS: &str = "No tool changes Caudra's settings";
const WALLED: &str = "is not open to the agents of this space";
const PAUSED: &str = "is paused";
const RELEASE_PAUSED: &str = r#"The space "Release" is paused"#;
const SPENT: &str = "has spent its budget of 5 tokens a day";
const TASK: &str = "Survey";
const TASK_BLOCKED: &str = "The task \\\"Survey\\\" blocks the tool file_glob";
const TASK_NOT_READING: &str = "The task \\\"Survey\\\" allows only commands that read";
const TASK_OUTSIDE: &str = "The task \\\"Survey\\\" lets agents change files only in the projects";
const TASK_SPENT: &str = "The task \\\"Survey\\\" has spent its budget";
const ASIDE: u64 = 20;
const TITLED: &str = "the session gets a title";
const PAID: &str = "everything is paid";
const ANY_OBJECT: &str = r#"{"type":"object"}"#;
const ITEMS: &str = "items.jsonl";
const ANSWERS: &str = "answers.jsonl";
const APP: &str = "jury";
/// The tool of [`APP`], which asks [`EMBEDDER`] and [`JUDGE`].
const ASK: &str = "ask";
const APPS_PATH: &str = "/api/apps";
const PROJECTS_REVIEW_PATH: &str = "/api/hub-projects/review";
const PROJECTS_SPLIT_PATH: &str = "/api/hub-projects/split";

fn list() -> Step {
    Step::call("file_glob", json!({"pattern": "*"}))
}

/// Has the shell make the file `name`.
fn touch(name: &str) -> Step {
    Step::call("shell", json!({"command": format!("touch {name}")}))
}

fn write(file: &Path) -> Step {
    Step::call("file_write", writing(file))
}

fn writing(file: &Path) -> Value {
    json!({"filePath": file, "content": CONTENT})
}

impl Hub {
    fn user(&self, args: &[&str]) -> Step {
        Step::User(self.space(args))
    }

    fn spent(&self, space: &str) -> u64 {
        let every_day = 0..u32::MAX.into();
        self.database()
            .spaces()
            .spend(&[self.id(space)].into(), every_day)
            .expect("spend")
            .tokens
    }

    /// The rows that the page of `space` shows of its sessions under `heading`.
    fn activity(&self, space: &str, heading: &str) -> Vec<Value> {
        let path = format!("/api/spaces/{}/activity", self.id(space));
        let activity = self.browser.json(Method::GET, &path, None);
        activity[heading].as_array().expect(heading).clone()
    }

    /// The items of `part` that the page of `space` says its sessions used.
    fn used(&self, space: &str, part: &str) -> Vec<String> {
        self.activity(space, "used")
            .iter()
            .filter(|used| used["part"] == part)
            .map(|used| used["item"].as_str().expect("an item").to_owned())
            .collect()
    }

    /// Which refusals the page of `space` shows, and whether what they refused only reads.
    fn refused(&self, space: &str) -> Vec<Value> {
        let rows = self.activity(space, "blocked").into_iter();
        rows.map(|row| json!([row["refusal"]["refusal"], row["refusal"]["reads"]]))
            .collect()
    }

    /// The folders that wait for a project on the `Projects` page.
    fn waiting_folders(&self) -> Vec<Value> {
        let review = self.browser.json(Method::GET, PROJECTS_REVIEW_PATH, None);
        review["folders"].as_array().expect("folders").clone()
    }

    /// What the requests of this machine were made for.
    fn purposes(&self) -> BTreeSet<String> {
        let buckets = self.database().usage_buckets(None).expect("ledger");
        buckets.into_iter().map(|bucket| bucket.purpose).collect()
    }

    /// Has a new session of `space` make `calls` of modules, and returns what each was answered.
    fn calls(&self, space: &str, calls: &[(&str, Value)]) -> Vec<String> {
        let (mut acp, session) = self.open(space, MODEL);
        let code = json!({CODE_FIELD: snippet(calls)});
        self.model.play([Step::call(CODE_TOOL_NAME, code)]);
        acp.prompt(&session, PROMPT);
        returned(&self.model.answers()[0])
    }

    /// `--bare` and `caudra batch` with `flags` in `folder`, which ask [`JUDGE`] once each.
    fn without_a_session(&self, flags: &[&str], folder: &Path) -> [Command; 2] {
        let row = json!({"id": PROMPT, "messages": [{"role": "user", "content": PROMPT}]});
        fs::write(folder.join(ITEMS), row.to_string()).expect("items");
        let bare = ["--print", "--bare", "--prompt", PROMPT];
        let batch = ["batch", ITEMS, "-o", ANSWERS];
        [bare, batch].map(|command| {
            let ask = ["-m", JUDGE, "--json-schema", ANY_OBJECT];
            let mut command = self.home.caudra(&[flags, &command, &ask].concat());
            command.current_dir(folder);
            command
        })
    }
}

/// The source of [`APP`], whose tool asks `question`.
fn asking_app(question: &Value) -> String {
    format!(
        r#"export const meta = {{
  name: "{APP}",
  description: "Has a model judge a text.",
  tools: {{
    {ASK}: {{ description: "Has a model judge a text.", input: {{ type: "object" }}, read_only: true }},
  }},
  uses: {{ embeddings: true, models: true }},
}};

export async function {ASK}(_input: {{}}, ctx: AppContext) {{
  await ctx.embeddings.embed(["{PROMPT}"]);
  return await ctx.models.structured({question});
}}
"#
    )
}

#[test]
fn a_change_reaches_the_turn_that_is_running() {
    let hub = Hub::start();
    let project = project_of(OWNER);
    let note = hub.folder(OWNER).join(NOTE);
    fs::write(&note, CONTENT).expect("note");
    let read = || Step::call("file_read", json!({"filePath": note}));

    run(&mut hub.space(&["share", "project", &project, INNER]));
    let (mut acp, session) = hub.open(INNER, MODEL);
    hub.model.play([
        read(),
        hub.user(&["share", "project", &project, INNER, "--stop"]),
        read(),
        list(),
        Step::User(hub.limit(OUTER, NO_LISTING)),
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
    run(&mut hub.limit(OUTER, NO_LISTING));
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

/// However an agent runs a command, a limit its space gets in the middle of a turn holds for it.
#[test]
fn a_space_runs_only_commands_that_read() {
    let hub = Hub::start();
    let folder = hub.folder(INNER);
    fs::write(folder.join(NOTE), CONTENT).expect("note");
    let (mut acp, session) = hub.open(INNER, MODEL);
    let batched = json!({"tool": "shell", "parameters": {"command": "touch batched"}});
    let starts_programs = snippet(&[("host.environment", json!([]))]);
    hub.model.play([
        touch("before"),
        Step::User(hub.limit(OUTER, ONLY_READING)),
        touch("direct"),
        Step::call(
            "shell",
            json!({"command": "touch aside", "background": true}),
        ),
        Step::call("batch", json!({"tool_calls": [batched]})),
        Step::call(CODE_TOOL_NAME, json!({CODE_FIELD: starts_programs})),
        Step::call("shell", json!({"command": READS})),
        Step::call("task", json!({"description": TASK, "prompt": PROMPT})),
        touch("delegated"),
    ]);
    acp.prompt(&session, PROMPT);

    let answers = hub.model.answers();
    let [_, refused @ .., status, _] = answers.as_slice() else {
        panic!("{answers:#?}");
    };
    assert_eq!(refused.len(), 4);
    for answer in refused {
        assert!(answer.contains(NOT_READING), "{answer}");
    }
    assert!(status.contains("?? before"), "{status}");
    let requests = hub.model.requests();
    let [.., subagent, _] = requests.as_slice() else {
        panic!("{requests:#?}");
    };
    assert!(subagent.contains(NOT_READING), "{subagent}");
    let made = ["before", "direct", "aside", "batched", "delegated"];
    let made = made.map(|name| folder.join(name).exists());
    assert_eq!(made, [true, false, false, false, false]);
}

/// They name programs that git and Caudra start later, by whatever name a tool finds them.
#[test]
fn no_tool_changes_global_settings_where_commands_only_read() {
    let hub = Hub::start();
    let project = hub.folder(GENERAL);
    let config = hub.home.0.path().join(CONFIG_HOME);
    let linked = project.join("gitconfig");
    fs::create_dir(config.join("git")).expect("git's folder");
    symlink(&linked, config.join("git/config")).expect("a link");
    run(&mut hub.limit(GENERAL, ONLY_READING));
    let files = [
        linked,
        config.join("git/attributes"),
        config.join(NAMESPACE).join("mcp.toml"),
        project.join(NOTE),
    ];

    let (mut acp, session) = hub.open(GENERAL, MODEL);
    hub.model.play(files.iter().map(|file| write(file)));
    acp.prompt(&session, PROMPT);

    let answers = hub.model.answers();
    assert_eq!(files.map(|file| file.exists()), [false, false, false, true]);
    for (answer, refusal) in answers.iter().zip([GIT_SETTINGS, GIT_SETTINGS, SETTINGS]) {
        assert!(answer.contains(refusal), "{answer}");
    }
}

#[test]
fn a_space_that_blocks_the_shell_allows_the_commands_that_read() {
    let hub = Hub::start();
    let folder = hub.folder(OUTER);
    fs::write(folder.join(NOTE), CONTENT).expect("note");
    let (mut acp, session) = hub.open(OUTER, MODEL);
    let status = || Step::call("shell", json!({"command": STATUS}));

    hub.model
        .play([Step::User(hub.limit(OUTER, NO_SHELL)), status()]);
    acp.prompt(&session, PROMPT);
    assert_eq!(hub.refused(OUTER), [json!(["blocked", true])]);

    run(&mut hub.space(&["allow", OUTER, READ_ONLY_COMMANDS]));
    hub.model.play([status(), touch("made")]);
    acp.prompt(&session, PROMPT);

    let answers = hub.model.answers();
    let [.., listed, refused] = answers.as_slice() else {
        panic!("{answers:#?}");
    };
    assert!(listed.contains("?? note.md"), "{listed}");
    assert!(refused.contains(NOT_READING), "{refused}");
    assert!(!folder.join("made").exists());
    assert_eq!(hub.refused(OUTER), [json!(["not_read_only", null])]);
}

/// However an agent names a file, a limit its space gets in the middle of a turn holds for it.
#[test]
fn a_space_changes_files_only_in_its_projects() {
    let hub = Hub::start();
    let home = hub.home.0.path();
    let own = hub.folder(INNER).join(NOTE);
    let (mut acp, session) = hub.open(INNER, MODEL);
    let batched = json!({"tool": "file_write", "parameters": writing(&home.join("batched"))});
    let drawn = home.join("drawn.excalidraw");
    let draws = snippet(&[("drawing.create", json!([drawn]))]);
    hub.model.play([
        write(&home.join("before")),
        Step::User(hub.limit(OUTER, ONLY_IN_PROJECTS)),
        write(&home.join("direct")),
        Step::call("batch", json!({"tool_calls": [batched]})),
        Step::call(CODE_TOOL_NAME, json!({CODE_FIELD: draws})),
        write(&own),
        Step::call("task", json!({"description": TASK, "prompt": PROMPT})),
        write(&home.join("delegated")),
    ]);
    acp.prompt(&session, PROMPT);

    let answers = hub.model.answers();
    let [_, refused @ .., _, _] = answers.as_slice() else {
        panic!("{answers:#?}");
    };
    assert_eq!(refused.len(), 3);
    for answer in refused {
        assert!(answer.contains(OUTSIDE), "{answer}");
    }
    let requests = hub.model.requests();
    let [.., subagent, _] = requests.as_slice() else {
        panic!("{requests:#?}");
    };
    assert!(subagent.contains(OUTSIDE), "{subagent}");
    assert_eq!(fs::read_to_string(own).expect("its own file"), CONTENT);
    let outside = [
        "before",
        "direct",
        "batched",
        "drawn.excalidraw",
        "delegated",
    ];
    let made = outside.map(|name| home.join(name).exists());
    assert_eq!(made, [true, false, false, false, false]);
    assert_eq!(hub.refused(OUTER), [json!(["outside_projects", null])]);
}

/// It is a project from its first session on.
#[test]
fn a_session_changes_a_new_repository_in_its_first_turn() {
    let hub = Hub::start();
    let folder = hub.home.0.path().join(NEW_FOLDER);
    run(Command::new("git").args(["init", "-q"]).arg(&folder));
    run(&mut hub.limit(GENERAL, ONLY_IN_PROJECTS));
    let (mut acp, session) = hub.open_in(&folder, json!({"model": MODEL}));
    let note = folder.join(NOTE);
    hub.model.play([write(&note)]);
    acp.prompt(&session, PROMPT);

    assert!(note.exists(), "{:#?}", hub.model.answers());
}

/// The user may work in any folder, and the page that makes it a project lists it by then.
#[test_case(GENERAL; "of_general")]
#[test_case(INNER; "of_another_space")]
fn a_session_changes_its_folder_once_the_user_makes_that_a_project(space: &str) {
    let hub = Hub::start();
    let folder = hub.home.0.path().join(NEW_FOLDER);
    fs::create_dir(&folder).expect("a folder");
    run(&mut hub.limit(space, ONLY_IN_PROJECTS));
    assert_eq!(hub.waiting_folders(), Vec::<Value>::new());
    let choices = json!({"model": MODEL, "space": hub.id(space)});
    let (mut acp, session) = hub.open_in(&folder, choices);
    let note = folder.join(NOTE);
    let mut write_note = || {
        hub.model.play([write(&note)]);
        acp.prompt(&session, PROMPT);
        (note.exists(), hub.model.answers().pop().expect("an answer"))
    };

    let (written, answer) = write_note();
    let way_out = format!("The user can make {} a project", folder.display());
    assert!(!written && answer.contains(&way_out), "{answer}");
    let waiting = hub.waiting_folders();
    let [listed] = waiting.as_slice() else {
        panic!("{waiting:#?}");
    };
    assert_eq!(listed["path"], json!(folder));
    let split = json!({"local_id": listed["local_id"]});
    hub.browser
        .json(Method::POST, PROJECTS_SPLIT_PATH, Some(split));

    let (written, answer) = write_note();
    assert!(written, "{answer}");
}

#[test_case("read_only_commands", |_| touch(NOTE), TASK_NOT_READING; "runs_only_commands_that_read")]
#[test_case("changes_only_in_projects", |hub| write(&hub.home.0.path().join(NOTE)), TASK_OUTSIDE; "changes_files_only_in_projects")]
fn a_task_where_its_call_says_so(limit: &str, step: fn(&Hub) -> Step, refusal: &str) {
    let hub = Hub::start();
    let (mut acp, session) = hub.open(INNER, MODEL);
    let limits = json!({limit: true});
    hub.model.play([
        Step::call(
            "task",
            json!({"description": TASK, "prompt": PROMPT, "limits": limits}),
        ),
        step(&hub),
    ]);
    acp.prompt(&session, PROMPT);

    let requests = hub.model.requests();
    let [_, _, subagent, _] = requests.as_slice() else {
        panic!("{requests:#?}");
    };
    assert!(subagent.contains(refusal), "{subagent}");
    let folders = [hub.folder(INNER), hub.home.0.path().to_path_buf()];
    let made = folders.map(|folder| folder.join(NOTE).exists());
    assert_eq!(made, [false; 2]);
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
    eventually(PAID, || {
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

/// The app belongs to another space, which shares it and pays for what its page asks.
#[test]
fn a_session_pays_for_the_models_its_snippets_and_apps_ask() {
    let hub = Hub::start();
    run(&mut hub.home.caudra(&["embeddings", "use", EMBEDDER]));
    let question = json!({"model": JUDGE, "input": PROMPT, "schema": {"type": "object"}});
    let test = json!({"tool": ASK, "embeddings": [{"answer": {}}], "models": [{"answer": {}}]});
    let draft = hub.folder(OWNER).join(APP);
    write_app(&draft, &asking_app(&question), ASK, &test);
    hub.calls(OWNER, &[("apps.publish", json!([APP]))]);
    let published = hub.model.requests().len();
    run(&mut hub.space(&["share", "app", APP, INNER]));

    let answers = hub.calls(
        INNER,
        &[
            ("embeddings.embed", json!([[PROMPT]])),
            ("models.structured", json!([question])),
            ("apps.call", json!([APP, ASK, {}])),
        ],
    );
    let asked = hub.model.requests().len();
    assert_eq!(hub.model.embedded(), 2, "{answers:#?}");
    let apps = hub.browser.json(Method::GET, APPS_PATH, None);
    let call = json!({"revision": apps["apps"][0]["revision"], "tool": ASK});
    let page = format!("{APPS_PATH}/{APP}/call");
    hub.browser.json(Method::POST, &page, Some(call));
    assert_eq!(hub.model.embedded(), 3);

    let [embedded, judged @ ..] = answers.as_slice() else {
        panic!("{answers:#?}");
    };
    assert!(embedded.contains(VECTOR), "{answers:#?}");
    let judged = judged.iter().filter(|answer| answer.contains(VERDICT));
    assert_eq!(judged.count(), 2, "{answers:#?}");
    let at_home = published + hub.model.requests().len() - asked;
    let expected = [asked, at_home].map(|requests| requests as u64 * REQUEST_TOKENS);
    eventually(PAID, || {
        [INNER, OWNER].map(|space| hub.spent(space)) == expected
    });
    let embedding = LimitPart::Model(ModelUse::Embedding).path();
    assert_eq!(
        hub.used(INNER, embedding),
        [format!("{EMBEDDER}/{EMBEDDER}")]
    );
}

/// `--bare` and `caudra batch` work where a session in their folder would, or where they are told.
#[test]
fn a_space_pays_for_requests_without_a_session_until_its_budget_is_spent() {
    let hub = Hub::start();
    let folder = hub.folder(INNER);
    let elsewhere = hub.without_a_session(&["--space", SIBLING], hub.home.0.path());
    for mut command in hub
        .without_a_session(&[], &folder)
        .into_iter()
        .chain(elsewhere)
    {
        run(&mut command);
    }
    assert_eq!(hub.model.requests().len(), 4);
    eventually(PAID, || {
        [INNER, SIBLING].map(|space| hub.spent(space)) == [2 * REQUEST_TOKENS; 2]
    });

    run(&mut hub.space(&["set", OUTER, "--budget", "5 tokens/day"]));
    hub.model.play([]);
    let answers = folder.join(ANSWERS);
    fs::remove_file(&answers).expect("the answers");
    for mut command in hub.without_a_session(&[], &folder) {
        let output = command.output().expect("caudra runs");
        let told = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{told}");
        assert!(told.contains(SPENT), "{told}");
    }
    assert!(hub.model.requests().is_empty());
    assert_eq!(fs::read_to_string(&answers).expect("no answers"), "");
}
