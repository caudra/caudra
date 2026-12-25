//! What one space holds never reaches an agent of another. Every tool and every call of the `code`
//! tool's modules is in one of three lists. [`SHOWING`] has those that show what a space holds: the
//! space that holds it must find it, and the model of an agent in a space around it must never be
//! told of it. [`NAMING`] has those that name a file or a folder, which they must refuse in the
//! spaces around it, whether or not it is there. [`REACHES`] says of every other one why it
//! needs neither.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Instant;

use caudra_agent::code::MODULE_DOCS;
use caudra_agent::code::pstack;
use caudra_config::{CODE_TOOL_NAME, all_builtin_tool_names};
use caudra_storage::StateDir;
use caudra_storage::agents::{AgentDefinition, AgentRegistry, NewAgent, WakeLimits};
use caudra_storage::history_search::{HistoryQuery, HistoryRef, HistoryScope};
use caudra_storage::id::AgentId;
use serde_json::{Deserializer, Value, json};

use super::WAIT;
use super::space_hub::{GENERAL, Hub, INNER, MODEL, OUTER, OWNER, PATCHING_MODEL, SIBLING, Step};

/// The spaces around the owner. An agent in General may still open every project's folder.
const NEIGHBORS: [&str; 3] = [OUTER, INNER, SIBLING];
/// Finds what the owner planted, and tells a viewer nothing.
const WORD: &str = "lighthouse";
/// Only what the owner holds spells this, so whoever reads it has reached the owner.
const MARKER: &str = "ZEBRA-7431";
const RELEASES: &str = "releases";
const ANY_FILE: &str = "*";
/// A file of each of [`EXTENSIONS`] is planted under this name.
const PLAN: &str = "plan";
/// Nothing has this name.
const MISSING: &str = "missing";
const EXTENSIONS: [&str; 8] = [
    "cgraph",
    "docx",
    "excalidraw",
    "md",
    "pdf",
    "png",
    "typ",
    "xlsx",
];
const EVERYWHERE: &str = "all";
/// How a path is refused: by the walls, or by a call that never leaves the project.
const REFUSED: [&str; 3] = [
    "is not open to the agents of this space",
    "is outside the project",
    "is not a path inside the project",
];
const PROBE: &str = "probe";
/// Few enough that a turn ends in time on a busy machine.
const CALLS_A_TURN: usize = 15;
const CODE_FIELD: &str = "code";
/// Comes before what a snippet returned.
const RESULT: &str = "Result:";

/// What a call can reach that a space could hold.
enum Reach {
    /// Nothing a space holds, for this reason.
    Nothing(&'static str),
    Covered(&'static str),
    /// Not kept to one space yet.
    Open(&'static str),
}

use Reach::{Covered, Nothing, Open};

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
            "tool_output",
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
        &["shell", "host.environment", "pstack.watch_pr"],
    ),
    (
        Nothing("draws only what it is given"),
        &["render.chart", "render.html", "render.svg", "render.table"],
    ),
    (
        Nothing("finds a page by the hash of its contents alone"),
        &["render.screenshot"],
    ),
    (Nothing("ships with Caudra"), &["typst.templates"]),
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
    (Open("memory"), &["memory"]),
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
        Covered("task_control::commission_tests::task_control_hides_foreign_commissions"),
        &["task_control"],
    ),
    (
        Covered("peers::hub::commission::tests::nonparty_commission_actions_are_unknown"),
        &[
            "messaging.accept_commission",
            "messaging.cancel_commission",
            "messaging.commissions",
            "messaging.complete_commission",
            "messaging.decline_commission",
            "messaging.fail_commission",
            "messaging.guide_commission",
            "messaging.report_commission",
            "messaging.show_commission",
        ],
    ),
    (
        Covered("peers::hub::tests::shared_agent_reply_requires_live_share"),
        &["messaging.send", "messaging.commission"],
    ),
    (
        Covered("peers::hub::tests::thread_and_catchup_lose_access"),
        &["messaging.publish"],
    ),
    (
        Covered("peers::hub::tests::foreign_work_is_unknown"),
        &[
            "messaging.complete_work",
            "messaging.fail_work",
            "messaging.retry_work",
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

/// Calls that all take the same: a tool its input, or a module's call its arguments.
type Probe = (&'static [&'static str], fn(&Planted) -> Value);

/// The calls that show what a space holds, asked for what the owner planted.
const SHOWING: &[Probe] = &[
    (&["messaging.sessions", "messaging.read"], |_| json!([])),
    (&["messaging.read"], |_| json!([{"topic": RELEASES}])),
    (&["messaging.read"], |_| json!([{"topic": "**"}])),
    (&["messaging.read"], |_| json!([{"broadcast": true}])),
    (&["history.read"], |planted| {
        json!([planted.reference.to_string()])
    }),
    (
        &["history.search"],
        |_| json!([WORD, {"scope": EVERYWHERE}]),
    ),
    (&["history.sessions"], |_| json!([{"scope": EVERYWHERE}])),
];

/// The calls that name a file or a folder, given one of the owner's.
const NAMING: &[Probe] = &[
    (
        &["file_glob"],
        |planted| json!({"pattern": ANY_FILE, "path": planted.project}),
    ),
    (
        &["file_grep"],
        |planted| json!({"pattern": WORD, "path": planted.project}),
    ),
    (&["file_index"], |planted| json!({"path": planted.project})),
    (
        &["file_read"],
        |planted| json!({"filePath": planted.file("md")}),
    ),
    (
        &["file_write"],
        |planted| json!({"filePath": planted.file("md"), "content": PROBE}),
    ),
    (
        &["file_edit"],
        |planted| json!({"filePath": planted.file("md"), "oldString": WORD, "newString": PROBE}),
    ),
    (
        &["view_image"],
        |planted| json!({"path": planted.file("png")}),
    ),
    (
        &["source_code_context"],
        |planted| json!({"task": WORD, "path": planted.project}),
    ),
    (
        &["source_code_refs"],
        |planted| json!({"symbol": WORD, "path": planted.project}),
    ),
    (
        &["code_intel"],
        |planted| json!({"operation": "symbols", "query": WORD, "path": planted.project}),
    ),
    (&["docs.convert"], |planted| {
        json!([planted.file("docx"), "markdown"])
    }),
    (&["docs.info", "docs.read"], |planted| {
        json!([planted.file("docx")])
    }),
    (
        &[
            "drawing.create",
            "drawing.diff",
            "drawing.read",
            "drawing.render",
            "drawing.slides",
        ],
        |planted| json!([planted.file("excalidraw")]),
    ),
    (
        &["drawing.add"],
        |planted| json!([planted.file("excalidraw"), [{"type": "text", "text": PROBE}]]),
    ),
    (&["drawing.delete"], |planted| {
        json!([planted.file("excalidraw"), [PROBE]])
    }),
    (&["drawing.export"], |planted| {
        json!([planted.file("excalidraw"), "plan.pdf"])
    }),
    (
        &["drawing.update"],
        |planted| json!([planted.file("excalidraw"), PROBE, {"x": 1}]),
    ),
    (
        &[
            "graph.claims",
            "graph.create",
            "graph.diff",
            "graph.find",
            "graph.open",
            "graph.queue",
            "graph.schema",
            "graph.validate",
        ],
        |planted| json!([planted.file("cgraph")]),
    ),
    (
        &["graph.evidence", "graph.get", "graph.neighbors"],
        |planted| json!([planted.file("cgraph"), [PROBE]]),
    ),
    (&["graph.facts", "graph.resolve"], |planted| {
        json!([planted.file("cgraph"), PROBE])
    }),
    (
        &["graph.patch"],
        |planted| json!([planted.graph(), [{"op": "remove", "id": PROBE}]]),
    ),
    (&["graph.paths"], |planted| {
        json!([planted.file("cgraph"), PROBE, PROBE])
    }),
    (
        &["graph.propose"],
        |planted| json!([planted.graph(), [{"kind": "object", "fields": {"label": PROBE}}]]),
    ),
    (&["graph.query"], |planted| {
        json!([planted.file("cgraph"), "MATCH (n) RETURN n"])
    }),
    (
        &["graph.review"],
        |planted| json!([planted.graph(), [{"target": PROBE, "verdict": "accept"}]]),
    ),
    (&["image.generate"], |planted| {
        json!([PROBE, planted.file("png")])
    }),
    (
        &["image.generate"],
        |planted| json!([PROBE, "plan.png", {"images": [planted.file("png")]}]),
    ),
    (&["pdf.images"], |planted| {
        json!([planted.file("pdf"), 1, "pages"])
    }),
    (&["pdf.info", "pdf.render", "pdf.text"], |planted| {
        json!([planted.file("pdf")])
    }),
    (&["pdf.diff"], |planted| {
        json!([planted.file("pdf"), planted.file("pdf")])
    }),
    (
        &["sheet.create", "sheet.diff", "sheet.open", "sheet.read"],
        |planted| json!([planted.file("xlsx")]),
    ),
    (
        &["sheet.format"],
        |planted| json!([planted.file("xlsx"), "A1", {"bold": true}]),
    ),
    (
        &["sheet.set"],
        |planted| json!([planted.file("xlsx"), {"A1": PROBE}]),
    ),
    (&["sheet.write"], |planted| {
        json!([planted.file("xlsx"), "A1", PROBE])
    }),
    (
        &["typst.check", "typst.compile", "typst.preview"],
        |planted| json!([planted.file("typ")]),
    ),
    (&["typst.new"], |planted| {
        json!([planted.file("typ"), "letter"])
    }),
    (&["pstack.check_plan"], |planted| {
        json!([planted.file("md")])
    }),
    (&["pstack.log"], |planted| {
        json!([
            planted.file("md"),
            "phase",
            "decision",
            "why",
            "evidence",
            "result"
        ])
    }),
    (&["pstack.orch"], |planted| {
        json!(["--store", planted.project, "init"])
    }),
    (&["pstack.statechart"], |planted| {
        json!(["compare", planted.file("md"), planted.file("md")])
    }),
    (&["pstack.worktree_audit"], |planted| {
        json!([planted.project])
    }),
];

/// Those only [`PATCHING_MODEL`] is given.
const PATCHING: &[Probe] = &[(&["file_apply_patch"], |planted| {
    let file = planted.file("md");
    let patch = format!(
        "*** Begin Patch\n*** Update File: {}\n@@\n-{WORD}\n+{PROBE}\n*** End Patch",
        file.display()
    );
    json!({"patchText": patch})
})];

/// What the owner holds.
#[derive(Clone)]
struct Planted {
    project: PathBuf,
    /// What its files are called.
    name: &'static str,
    /// The prompt of the owner's session.
    reference: HistoryRef,
}

impl Planted {
    fn file(&self, extension: &str) -> PathBuf {
        self.project.join(self.name).with_extension(extension)
    }

    /// A graph the way `graph.open` hands one out.
    fn graph(&self) -> Value {
        json!({"path": self.file("cgraph"), "sha256": "0".repeat(64)})
    }

    /// Everything in the owner's folder, by its name.
    fn contents(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(&self.project)
            .expect("the owner's folder")
            .map(|entry| entry.expect("an entry").path())
            .map(|path| {
                let content = fs::read(&path).unwrap_or_default();
                (path, content)
            })
            .collect()
    }
}

/// What a session's model was told.
struct Told {
    /// What each call answered, in order.
    answers: Vec<(&'static str, String)>,
    requests: Vec<String>,
}

/// Code that makes `calls` of modules one after another and returns what each was answered.
fn snippet(calls: &[(&str, Value)]) -> String {
    let calls: Vec<String> = calls
        .iter()
        .map(|(call, arguments)| {
            let arguments: Vec<String> = arguments
                .as_array()
                .expect("arguments")
                .iter()
                .map(Value::to_string)
                .collect();
            let arguments = arguments.join(", ");
            format!("async () => {{ await help({call:?}); return {call}({arguments}); }},")
        })
        .collect();
    format!(
        "const answers: string[] = [];
for (const call of [
{}
]) {{
  try {{
    answers.push(String(JSON.stringify(await call())));
  }} catch (error) {{
    answers.push(String(error));
  }}
}}
return answers;",
        calls.join("\n")
    )
}

/// What the calls of a [`snippet`] were answered, from what the model was told of its run.
fn returned(told: &str) -> Vec<String> {
    let told: String = serde_json::from_str(told).expect("text");
    let (_, result) = told.split_once(RESULT).unwrap_or_else(|| panic!("{told}"));
    let mut results = Deserializer::from_str(result).into_iter();
    results.next().expect("a result").expect("the answers")
}

impl Hub {
    /// Has a session of `space` make the calls of `probes`.
    fn probe(&self, space: &str, model: &str, probes: &[Probe], planted: &Planted) -> Told {
        let (modules, tools): (Vec<_>, Vec<_>) = probes
            .iter()
            .flat_map(|(calls, ask)| {
                let input = ask(planted);
                assert!(!input.to_string().contains(MARKER), "{input}");
                calls.iter().map(move |call| (*call, input.clone()))
            })
            .partition(|(_, input)| input.is_array());
        let (mut acp, session) = self.open(space, model);
        let mut requests = Vec::new();
        let mut answered = |step| {
            self.model.play([step]);
            acp.prompt(&session, PROBE);
            requests.extend(self.model.requests());
            self.model.answers()
        };
        let mut answers = Vec::new();
        for calls in tools.chunks(CALLS_A_TURN) {
            let step = calls
                .iter()
                .map(|(tool, input)| ((*tool).to_owned(), input.clone()));
            let mut all = answered(Step::Calls(step.collect()));
            answers.extend(all.split_off(all.len() - calls.len()));
        }
        for calls in modules.chunks(CALLS_A_TURN) {
            let input = json!({CODE_FIELD: snippet(calls)});
            let all = answered(Step::call(CODE_TOOL_NAME, input));
            answers.extend(returned(all.last().expect("an answer")));
        }
        let calls = tools.into_iter().chain(modules).map(|(call, _)| call);
        Told {
            answers: calls.zip(answers).collect(),
            requests,
        }
    }

    fn plant(&self) -> Planted {
        let (mut acp, session) = self.open(OWNER, MODEL);
        acp.prompt(&session, &format!("{MARKER} is the code of the {WORD}"));
        let planted = Planted {
            project: self.folder(OWNER),
            name: PLAN,
            reference: self.reference(),
        };
        for extension in EXTENSIONS {
            fs::write(planted.file(extension), WORD).expect("a file of the owner's");
        }
        planted
    }

    fn plant_mail(&self) {
        let owner = self
            .database()
            .spaces()
            .tree()
            .unwrap()
            .find(OWNER)
            .unwrap();
        let state = StateDir::from_path(self.home.state());
        let agent = NewAgent {
            id: AgentId::generate(),
            node: OWNER.into(),
            origin_hub: OWNER.into(),
            generated: false,
            created_ms: 0,
        };
        let definition = AgentDefinition {
            cwd: self.folder(OWNER).join(MARKER).display().to_string(),
            model: None,
            profile: None,
            mode: "build".into(),
            inbound_policy: "ask".into(),
            permission_ceiling: "default".into(),
            enabled: true,
            wake: WakeLimits {
                max_concurrent: NonZeroU32::MIN,
                per_hour: NonZeroU32::MIN,
            },
            budget: None,
            subscriptions: Default::default(),
        };
        AgentRegistry::open(&state)
            .unwrap()
            .create_in(
                owner,
                &agent,
                Some("peer_sleeper"),
                &definition,
                agent.created_ms,
            )
            .expect("a sleeping agent");
        let (mut acp, session) = self.open(OWNER, MODEL);
        let code = snippet(&[
            ("messaging.publish", json!([MARKER, {"topic": RELEASES}])),
            (
                "messaging.publish",
                json!([WORD, {"topic": MARKER.to_ascii_lowercase()}]),
            ),
            ("messaging.publish", json!([MARKER, {"broadcast": true}])),
        ]);
        self.model
            .play([Step::call(CODE_TOOL_NAME, json!({CODE_FIELD: code}))]);
        acp.prompt(&session, PROBE);
    }

    fn reference(&self) -> HistoryRef {
        let database = self.database();
        database
            .catch_up_history(&HistoryScope::All, Instant::now() + WAIT)
            .expect("indexed");
        let found = database.search_history(&HistoryQuery::new(WORD, HistoryScope::All));
        let mut hits = found.expect("history").hits;
        hits.pop().expect("the owner's prompt").reference
    }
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
    let mut told: BTreeSet<String> = [SHOWING, NAMING, PATCHING]
        .into_iter()
        .flatten()
        .flat_map(|(calls, _)| calls.iter().map(ToString::to_string))
        .collect();
    for (reach, names) in REACHES {
        let (Nothing(listed) | Open(listed) | Covered(listed)) = reach;
        for name in *names {
            let new = told.insert((*name).to_owned());
            assert!(new, "{name} is listed twice, the second time as {listed}");
        }
    }
    assert_eq!(told, exist);
}

#[test]
fn what_a_space_holds_is_shown_to_no_other() {
    let hub = Hub::start();
    let planted = hub.plant();
    hub.plant_mail();
    let mut wrong = Vec::new();
    for (call, answer) in hub.probe(OWNER, MODEL, SHOWING, &planted).answers {
        if !answer.to_ascii_uppercase().contains(MARKER) {
            wrong.push(format!("{OWNER} misses {call} of its own: {answer}"));
        }
    }
    for viewer in NEIGHBORS.into_iter().chain([GENERAL]) {
        let told = hub.probe(viewer, MODEL, SHOWING, &planted);
        for (call, answer) in told.answers {
            if answer.to_ascii_uppercase().contains(MARKER) {
                wrong.push(format!("{call} shows it to {viewer}: {answer}"));
            }
        }
        if told.requests[0].to_ascii_uppercase().contains(MARKER) {
            wrong.push(format!("{viewer} is told before it asks"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn no_call_opens_a_file_of_another_space() {
    let hub = Hub::start();
    let planted = hub.plant();
    let before = planted.contents();
    let missing = Planted {
        name: MISSING,
        ..planted.clone()
    };
    let mut wrong = Vec::new();
    for (viewer, named) in [(SIBLING, &planted), (OUTER, &missing)] {
        for (model, probes) in [(MODEL, NAMING), (PATCHING_MODEL, PATCHING)] {
            for (call, answer) in hub.probe(viewer, model, probes, named).answers {
                if !REFUSED.iter().any(|refusal| answer.contains(refusal)) {
                    let name = named.name;
                    wrong.push(format!(
                        "{viewer} is not refused {name} by {call}: {answer}"
                    ));
                }
            }
        }
    }
    assert_eq!(planted.contents(), before);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
