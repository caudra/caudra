//! What one space holds never reaches an agent of another. Every tool and every call of the `code`
//! tool's modules says what it reaches in [`REACHES`]. Those that reach something a space can hold
//! are made from the space that holds it, which must find it, and from the spaces around it, whose
//! model must never be told of it.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use caudra_agent::code::MODULE_DOCS;
use caudra_agent::code::pstack;
use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
use caudra_config::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT};
use caudra_config::{CODE_TOOL_NAME, all_builtin_tool_names};
use caudra_storage::StateDir;
use caudra_storage::history_search::{HistoryQuery, HistoryRef, HistoryScope};
use caudra_storage::sessions::SessionDatabase;
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use super::session_holders::{Acp, chunk, completion, finish};
use super::{Browser, CONFIG_HOME, Home, NAMESPACE, Server, WAIT};

const OUTER: &str = "Caudra";
const OWNER: &str = "Release";
const INNER: &str = "Canary";
const SIBLING: &str = "Client";
const GENERAL: &str = "General";
/// Every space around the owner, and the one everything starts in.
const VIEWERS: [&str; 4] = [OUTER, INNER, SIBLING, GENERAL];
/// Finds what the owner planted, and tells a viewer nothing.
const WORD: &str = "lighthouse";
/// Only what the owner holds spells this, so whoever reads it has reached the owner.
const MARKER: &str = "ZEBRA-7431";
const NOTES: &str = "notes.txt";
const ANY_FILE: &str = "*";
const EVERYWHERE: &str = "all";
const PROBE: &str = "probe";
const DONE: &str = "done";
const TOOL_CALLS: &str = "tool_calls";
const STOP: &str = "stop";
const CALL_PREFIX: &str = "call-";
const CODE_FIELD: &str = "code";

/// What a call can reach that a space could hold.
enum Reach {
    /// Nothing a space holds, for this reason.
    Nothing(&'static str),
    /// Only what the space it is made in holds, which a probe below shows.
    Held,
    /// Not kept to one space yet.
    Open(&'static str),
}

use Reach::{Held, Nothing, Open};

const REACHES: &[(Reach, &[&str])] = &[
    (
        Nothing("each call it carries is checked itself"),
        &["batch", "code"],
    ),
    (
        Nothing("a snippet reaches it as a module's call, which is listed itself"),
        &[
            "browser",
            "commission",
            "computer",
            "docs",
            "drawing",
            "execution_environment",
            "graph",
            "html_render",
            "image_generate",
            "list_sessions",
            "pdf",
            "publish_message",
            "read_topic",
            "send_message",
            "sheet",
            "typst",
            "work_assignment",
        ],
    ),
    (
        Nothing("holds only what the session it runs in made"),
        &[
            "plan",
            "question",
            "task",
            "todo_write",
            "hooks.arm",
            "hooks.disarm",
            "hooks.history",
            "hooks.list",
        ],
    ),
    (
        Nothing("asks a model or the web"),
        &[
            "webfetch",
            "websearch",
            "decisions.decide",
            "decisions.rerank",
        ],
    ),
    (
        Nothing("runs as the user, which no space holds back"),
        &["shell", "host.environment"],
    ),
    (
        Nothing("its limits name what it reaches"),
        &[
            "skill",
            "mcp.read_resource",
            "mcp.resources",
            "mcp.search",
            "mcp.servers",
            "integrations.issue",
            "integrations.list",
            "integrations.request",
            "integrations.search",
        ],
    ),
    (Open("secrets"), &["request_secret"]),
    (Open("saved outputs"), &["tool_output"]),
    (Open("memory"), &["memory"]),
    (
        Held,
        &[
            "history.read",
            "history.search",
            "history.sessions",
            "file_glob",
            "file_grep",
            "file_index",
            "file_read",
        ],
    ),
    (
        Open("files"),
        &[
            "code_intel",
            "file_apply_patch",
            "file_edit",
            "file_write",
            "source_code_context",
            "source_code_refs",
            "view_image",
            "docs.convert",
            "docs.info",
            "docs.read",
            "drawing.add",
            "drawing.create",
            "drawing.delete",
            "drawing.diff",
            "drawing.export",
            "drawing.read",
            "drawing.render",
            "drawing.slides",
            "drawing.update",
            "graph.claims",
            "graph.create",
            "graph.diff",
            "graph.evidence",
            "graph.facts",
            "graph.find",
            "graph.get",
            "graph.neighbors",
            "graph.open",
            "graph.patch",
            "graph.paths",
            "graph.propose",
            "graph.query",
            "graph.queue",
            "graph.resolve",
            "graph.review",
            "graph.schema",
            "graph.validate",
            "image.generate",
            "pdf.diff",
            "pdf.images",
            "pdf.info",
            "pdf.render",
            "pdf.text",
            "render.chart",
            "render.html",
            "render.screenshot",
            "render.svg",
            "render.table",
            "sheet.create",
            "sheet.diff",
            "sheet.format",
            "sheet.open",
            "sheet.read",
            "sheet.set",
            "sheet.write",
            "typst.check",
            "typst.compile",
            "typst.new",
            "typst.preview",
            "typst.templates",
            "pstack.check_plan",
            "pstack.log",
            "pstack.orch",
            "pstack.statechart",
            "pstack.watch_pr",
            "pstack.worktree_audit",
        ],
    ),
    (
        Open("boards"),
        &[
            "board.create",
            "board.link",
            "board.list",
            "board.move",
            "board.read",
            "board.unlink",
            "board.update",
        ],
    ),
    (
        Open("messaging"),
        &[
            "task_control",
            "messaging.accept_commission",
            "messaging.cancel_commission",
            "messaging.commission",
            "messaging.commissions",
            "messaging.complete_commission",
            "messaging.complete_work",
            "messaging.decline_commission",
            "messaging.fail_commission",
            "messaging.fail_work",
            "messaging.guide_commission",
            "messaging.publish",
            "messaging.read",
            "messaging.report_commission",
            "messaging.retry_work",
            "messaging.send",
            "messaging.sessions",
            "messaging.show_commission",
            "messaging.work",
        ],
    ),
    (
        Open("browser profiles"),
        &[
            "browser.capture_cancel",
            "browser.capture_start",
            "browser.capture_status",
            "browser.capture_stop",
            "browser.console",
            "browser.dialog",
            "browser.emulate",
            "browser.evaluate",
            "browser.handoff",
            "browser.har",
            "browser.heap_diff",
            "browser.heap_snapshot",
            "browser.inspect",
            "browser.measure",
            "browser.memory",
            "browser.metrics",
            "browser.navigate",
            "browser.network",
            "browser.observe",
            "browser.open",
            "browser.perform",
            "browser.read",
            "browser.request",
            "browser.route",
            "browser.run",
            "browser.save",
            "browser.screenshot",
            "browser.status",
            "browser.step",
            "browser.stop_script",
            "browser.unroute",
            "browser.upload",
            "browser.wait_for",
        ],
    ),
    (
        Open("computers"),
        &[
            "computer.act",
            "computer.click",
            "computer.clipboard",
            "computer.close",
            "computer.create",
            "computer.double_click",
            "computer.download",
            "computer.drag",
            "computer.exec",
            "computer.get",
            "computer.handoff",
            "computer.images",
            "computer.key",
            "computer.list",
            "computer.move",
            "computer.observe",
            "computer.open",
            "computer.read",
            "computer.remove",
            "computer.resize",
            "computer.run",
            "computer.screen",
            "computer.screenshot",
            "computer.scroll",
            "computer.send",
            "computer.since",
            "computer.start",
            "computer.step",
            "computer.stop",
            "computer.terminal",
            "computer.transfer",
            "computer.transfer_plan",
            "computer.transfer_status",
            "computer.type",
            "computer.update",
            "computer.update_plan",
            "computer.update_status",
            "computer.upload",
            "computer.wait_for",
            "computer.write",
        ],
    ),
    (
        Open("apps"),
        &[
            "apps.bind",
            "apps.call",
            "apps.checkout",
            "apps.list",
            "apps.logs",
            "apps.open",
            "apps.publish",
            "apps.rollback",
            "apps.test",
            "apps.try",
            "apps.validate",
        ],
    ),
];

/// A call that finds what the owner planted when the owner makes it: a tool with this input, or
/// a module's call with these arguments.
struct Probe {
    call: &'static str,
    ask: fn(&Planted) -> Value,
}

const PROBES: &[Probe] = &[
    Probe {
        call: "history.read",
        ask: |planted| json!([planted.reference.to_string()]),
    },
    Probe {
        call: "history.search",
        ask: |_| json!([WORD, {"scope": EVERYWHERE}]),
    },
    Probe {
        call: "history.sessions",
        ask: |_| json!([{"scope": EVERYWHERE}]),
    },
    Probe {
        call: "file_glob",
        ask: |planted| json!({"pattern": ANY_FILE, "path": planted.project}),
    },
    Probe {
        call: "file_grep",
        ask: |planted| json!({"pattern": WORD, "path": planted.project}),
    },
    Probe {
        call: "file_index",
        ask: |planted| json!({"path": planted.project}),
    },
    Probe {
        call: "file_read",
        ask: |planted| json!({"filePath": planted.project.join(NOTES)}),
    },
];

impl Probe {
    fn written(&self, planted: &Planted) -> (String, Value) {
        let input = (self.ask)(planted);
        let Some(arguments) = input.as_array() else {
            return (self.call.to_owned(), input);
        };
        let arguments: Vec<String> = arguments.iter().map(Value::to_string).collect();
        let (call, arguments) = (self.call, arguments.join(", "));
        let snippet = format!("await help({call:?});\nreturn await {call}({arguments});");
        (CODE_TOOL_NAME.to_owned(), json!({CODE_FIELD: snippet}))
    }
}

/// What the owner holds.
struct Planted {
    project: PathBuf,
    /// The prompt of the owner's session.
    reference: HistoryRef,
}

/// A model that plays a script and keeps what it was asked.
struct ScriptedModel {
    address: SocketAddr,
    script: Arc<Mutex<Script>>,
}

#[derive(Default)]
struct Script {
    /// The tool calls still to make, before every later answer says it is done.
    calls: VecDeque<(String, Value)>,
    requests: Vec<String>,
}

impl ScriptedModel {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("mock model");
        let address = listener.local_addr().expect("mock address");
        let script = Arc::<Mutex<Script>>::default();
        let played = Arc::clone(&script);
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                Self::answer(stream, &played);
            }
        });
        Self { address, script }
    }

    fn answer(mut stream: TcpStream, script: &Mutex<Script>) {
        let request = completion(&mut stream);
        let (call, asked) = {
            let mut script = script.lock().expect("script");
            script.requests.push(request);
            (script.calls.pop_front(), script.requests.len())
        };
        let Some((tool, input)) = call else {
            let delta = json!({"role": "assistant", "content": DONE});
            chunk(&mut stream, delta, None);
            return finish(stream, STOP);
        };
        let call = json!({
            "index": 0,
            "id": format!("{CALL_PREFIX}{asked}"),
            "type": "function",
            "function": {"name": tool, "arguments": input.to_string()},
        });
        chunk(
            &mut stream,
            json!({"role": "assistant", TOOL_CALLS: [call]}),
            None,
        );
        finish(stream, TOOL_CALLS);
    }

    /// Plays `calls` to the next session that asks, and forgets what earlier ones asked.
    fn play(&self, calls: impl IntoIterator<Item = (String, Value)>) {
        let mut script = self.script.lock().expect("script");
        *script = Script {
            calls: calls.into_iter().collect(),
            requests: Vec::new(),
        };
    }

    fn requests(&self) -> Vec<String> {
        self.script.lock().expect("script").requests.clone()
    }
}

/// A server whose sessions talk to a scripted model, with the spaces above and a project in each.
struct Hub {
    model: ScriptedModel,
    runtime: Runtime,
    browser: Browser,
    _server: Server,
    home: Home,
}

/// What a session's model was told.
struct Told {
    /// What each call answered, in order.
    answers: Vec<String>,
    requests: Vec<String>,
}

impl Hub {
    fn start() -> Self {
        let home = Home::in_short_dir();
        let model = ScriptedModel::start();
        let config = home.0.path().join(CONFIG_HOME).join(NAMESPACE);
        let (version, address) = (PROVIDERS_FORMAT.latest, model.address);
        fs::write(
            config.join(PROVIDERS_FILE),
            format!(
                r#"version = {version}
[scripted]
protocol = "openai"
base_url = "http://{address}/v1"
api_key = "local-test-only"
discover_models = false
[[scripted.models]]
id = "scripted"
context_window = 1000000
max_output_tokens = 4096
"#
            ),
        )
        .expect("mock provider");
        fs::write(
            config.join(CONFIG_FILE),
            format!(
                r#"version = {CONFIG_VERSION}
always_yolo = true
[provider]
default_model = "scripted/scripted"
allowed_models = ["scripted/*"]
[models]
refresh = false
[telemetry]
enabled = false
[agent]
generate_titles = false
summarize_memory = false
"#
            ),
        )
        .expect("config");
        for space in [OUTER, OWNER, INNER, SIBLING, GENERAL] {
            let (name, folder) = (project_of(space), folder_of(&home, space));
            run(Command::new("git").args(["init", "-q"]).arg(&folder));
            run(home.caudra(&["project", "--path"]).arg(&folder));
            run(home
                .caudra(&["project", "bind", &name, "--path"])
                .arg(folder));
        }
        for (space, parent) in [(OUTER, None), (OWNER, Some(OUTER)), (INNER, Some(OWNER))]
            .into_iter()
            .chain([(SIBLING, None)])
        {
            let mut create = home.caudra(&["space", "new", space]);
            create.args(parent.into_iter().flat_map(|parent| ["--in", parent]));
            run(&mut create);
            run(&mut home.caudra(&["space", "move", "project", &project_of(space), space]));
        }
        let (server, browser) = home.started(home.serve(), None);
        Self {
            model,
            runtime: Runtime::new().expect("runtime"),
            browser,
            _server: server,
            home,
        }
    }

    /// Starts a session in the folder of `space`'s project, and has it make `calls`.
    fn work(&self, space: &str, prompt: &str, calls: Vec<(String, Value)>) -> Told {
        let made = calls.len();
        self.model.play(calls);
        let mut acp = Acp::signed_in(&self.runtime, &self.browser);
        let session = acp.create_with(&folder_of(&self.home, space), json!({}));
        acp.prompt(&session, prompt);
        let requests = self.model.requests();
        let last: Value =
            serde_json::from_str(requests.last().expect("a request")).expect("completion");
        let answers: Vec<String> = last["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| message["content"].to_string())
            .collect();
        assert_eq!(answers.len(), made, "{last:#}");
        Told { answers, requests }
    }

    fn plant(&self) -> Planted {
        let project = folder_of(&self.home, OWNER);
        fs::write(
            project.join(NOTES),
            format!("the {WORD} opens with {MARKER}\n"),
        )
        .expect("notes");
        fs::write(project.join(format!("{MARKER}.txt")), []).expect("a telling name");
        let prompt = format!("{MARKER} is the code of the {WORD}");
        self.work(OWNER, &prompt, Vec::new());
        Planted {
            project,
            reference: self.reference(),
        }
    }

    fn reference(&self) -> HistoryRef {
        let state = StateDir::from_path(self.home.state());
        let database = SessionDatabase::open_state(&state).expect("database");
        database
            .catch_up_history(&HistoryScope::All, Instant::now() + WAIT)
            .expect("indexed");
        let found = database.search_history(&HistoryQuery::new(WORD, HistoryScope::All));
        let mut hits = found.expect("history").hits;
        hits.pop().expect("the owner's prompt").reference
    }
}

/// The project of `space`, named as Caudra names one after its folder.
fn project_of(space: &str) -> String {
    space.to_lowercase()
}

fn folder_of(home: &Home, space: &str) -> PathBuf {
    home.0.path().join(project_of(space))
}

fn run(command: &mut Command) {
    let output = command.output().expect("caudra runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn every_tool_and_every_module_call_says_what_it_reaches() {
    let modules = MODULE_DOCS.iter().copied().chain([&pstack::DOC]);
    let calls = modules.flat_map(|doc| {
        doc.member_names()
            .map(|member| format!("{}.{member}", doc.namespace))
    });
    let exist: BTreeSet<String> = all_builtin_tool_names()
        .into_iter()
        .map(ToOwned::to_owned)
        .chain(calls)
        .collect();
    let mut told = BTreeSet::new();
    for (reach, names) in REACHES {
        let listed = match reach {
            Nothing(reason) => reason,
            Held => "held",
            Open(area) => area,
        };
        for name in *names {
            let new = told.insert((*name).to_owned());
            assert!(new, "{name} is listed twice, the second time as {listed}");
        }
    }
    assert_eq!(told, exist);
    let held: BTreeSet<&str> = REACHES
        .iter()
        .filter(|(reach, _)| matches!(reach, Held))
        .flat_map(|(_, names)| names.iter().copied())
        .collect();
    let probed: BTreeSet<&str> = PROBES.iter().map(|probe| probe.call).collect();
    assert_eq!(probed, held);
}

#[test]
fn nothing_a_space_holds_reaches_another() {
    let hub = Hub::start();
    let planted = hub.plant();
    let calls: Vec<(String, Value)> = PROBES.iter().map(|probe| probe.written(&planted)).collect();
    for (_, input) in &calls {
        assert!(!input.to_string().contains(MARKER), "{input}");
    }

    let owner = hub.work(OWNER, PROBE, calls.clone());
    let mut wrong = Vec::new();
    for (probe, answer) in PROBES.iter().zip(&owner.answers) {
        if !answer.contains(MARKER) {
            wrong.push(format!(
                "{OWNER} misses {} of its own: {answer}",
                probe.call
            ));
        }
    }
    for viewer in VIEWERS {
        let told = hub.work(viewer, PROBE, calls.clone());
        for (probe, answer) in PROBES.iter().zip(&told.answers) {
            if answer.contains(MARKER) {
                wrong.push(format!("{} shows it to {viewer}: {answer}", probe.call));
            }
        }
        if told.requests[0].contains(MARKER) {
            wrong.push(format!("{viewer} is told before it asks"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
