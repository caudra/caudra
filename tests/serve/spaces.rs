//! What one space holds never reaches an agent of another. Every tool and every call of the `code`
//! tool's modules is in one of three lists. [`SHOWING`] has those that show what a space holds: the
//! space that holds it must find it, and the model of an agent in a space around it must never be
//! told of it. [`NAMING`] has those that name a file or a folder, which they must refuse in the
//! spaces around it, whether or not it is there. [`REACHES`] says of every other one why it
//! needs neither.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::num::NonZeroU32;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Instant;

use caudra_agent::code::MODULE_DOCS;
use caudra_agent::code::pstack;
use caudra_agent::memory::store::collection_dir;
use caudra_agent::origin_capture::SESSION_VARIABLE;
use caudra_agent::peers::NO_HUB;
use caudra_agent::peers::hub::OWNER_ONLY;
use caudra_agent::projects::MARKER_PATH;
use caudra_config::{CODE_TOOL_NAME, all_builtin_tool_names};
use caudra_serve::PROFILES_NEED_SERVE;
use caudra_serve::agents::NO_AGENT_HUB;
use caudra_serve::commissions::NO_COMMISSION_HUB;
use caudra_storage::StateDir;
use caudra_storage::agents::{AgentDefinition, AgentRegistry, NewAgent, WakeLimits};
use caudra_storage::history_search::{HistoryQuery, HistoryRef, HistoryScope};
use caudra_storage::id::{AgentId, SessionId};
use caudra_storage::memory_collections::{Collection, CollectionDraft, CreatedBy};
use caudra_storage::memory_journal::MemoryJournal;
use caudra_storage::secrets::save_remembered_secret;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces;
use http::Method;
use serde_json::{Deserializer, Value, json};
use test_case::test_case;

use super::computer_sessions::{COMPUTERS_PATH, install_runtime};
use super::session_holders::Acp;
use super::space_hub::{
    GENERAL, Hub, INNER, MODEL, OUTER, OWNER, PATCHING_MODEL, SIBLING, Step, run,
};
use super::space_limits::{ONLY_IN_PROJECTS, ONLY_READING, OUTSIDE};
use super::{Home, WAIT};

/// The spaces around the owner. An agent in General may still open every project's folder.
const NEIGHBORS: [&str; 3] = [OUTER, INNER, SIBLING];
/// Finds what the owner planted, and tells a viewer nothing.
const WORD: &str = "lighthouse";
/// Only what the owner holds spells this, so whoever reads it has reached the owner.
const MARKER: &str = "ZEBRA-7431";
const RELEASES: &str = "releases";
/// A saved secret of the owner's. The name of a variable takes no `-`.
const SECRET: &str = "ZEBRA_7431";
const SECRET_VALUE: &str = "kept-by-the-owner";
const PRINT_SECRETS: &str = "env | grep _7431";
const ANY_FILE: &str = "*";
/// A file of each of [`EXTENSIONS`] and the draft of [`APP`] are planted under this name.
const PLAN: &str = "plan";
/// Nothing has this name.
const MISSING: &str = "missing";
/// A folder in the owner's.
const FOLDER: &str = "folder";
/// A link to it, in the folder of another space.
const LINK: &str = "link";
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
/// The tool, and the kind of item, that memory is.
const MEMORY: &str = "memory";
const LOCAL: &str = "local";
/// A collection of the owner's that every project would see.
const COLLECTION: &str = "beacons";
const NOTE: &str = "lighthouse.md";
/// An app of the owner's. The draft [`PROBE`] in the project of every space has its name, too.
const APP: &str = "deploy";
const APP_SOURCE: &str = "app.ts";
const APP_TESTS: &str = "tests";
/// The tool of [`APP`] that writes to its log and its state.
const MARK: &str = "mark";
/// The tool of [`APP`] that shows its state.
const READ: &str = "read";
/// How a path is refused: by the walls, or by a call that never leaves the project.
const REFUSED: [&str; 4] = [
    "is not open to the agents of this space",
    "is or holds a folder of another space",
    "is outside the project",
    "is not a path inside the project",
];
const REPOSITORY: &str = ".git";
/// How a change in it is refused where only commands that read may run.
const KEPT: &str = "No tool changes files in .git, because git runs programs that are named there.";
/// The calls of [`NAMING`] and [`PATCHING`] that would change the file they name. The other calls of
/// `sheet` are absent because the planted file is no workbook.
const CHANGING: [&str; 18] = [
    "browser.save",
    "browser.screenshot",
    "computer.download",
    "drawing.add",
    "drawing.create",
    "drawing.delete",
    "drawing.export",
    "drawing.update",
    "file_apply_patch",
    "file_edit",
    "file_write",
    "graph.create",
    "graph.patch",
    "graph.propose",
    "graph.review",
    "image.generate",
    "sheet.create",
    "typst.compile",
];
/// Those that would change one only outside [`REPOSITORY`]: `docs.convert` and `typst.new` never
/// write there, and `pstack` does not run where only commands that read may.
const CHANGING_ELSEWHERE: [&str; 5] = [
    "docs.convert",
    "pstack.log",
    "pstack.orch",
    "pstack.statechart",
    "typst.new",
];
const PROBE: &str = "probe";
/// A drawing in the project of every space.
const DRAWING: &str = "probe.excalidraw";
const PROFILES_PATH: &str = "/api/n/self/browser/profiles";
/// The owner's computer.
const BOX: &str = "box";
/// A file in it.
const GUEST_FILE: &str = "/home/ubuntu/notes";
/// A computer that every space may use.
const SHARED: &str = "yard";
/// What the Caudra that runs the call was started with, its keys included.
const ENVIRONMENT: &str = "/proc/self/environ";
/// Few enough that a turn ends in time on a busy machine.
const CALLS_A_TURN: usize = 15;
/// Where the tests that [`Covered`] names are.
const TESTED_SOURCES: [&str; 2] = ["caudra-agent/src", "caudra-serve/src"];
/// How far rustfmt indents what a module holds.
const INDENT: usize = 4;
const TEST_ATTRIBUTE: &str = "#[test";
const NO_KERNEL: &str = "computers need their Linux kernel first";
pub(super) const CODE_FIELD: &str = "code";
/// Comes before what a snippet returned.
const RESULT: &str = "Result:";

/// What a call can reach that a space could hold.
enum Reach {
    /// Nothing a space holds, for this reason.
    Nothing(&'static str),
    /// Only what its own space holds, as this test of `caudra-agent` or `caudra-serve` shows.
    Covered(&'static str),
}

use Reach::{Covered, Nothing};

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
            "computer.transfer_status",
        ],
    ),
    (
        Nothing("asks a model or the web"),
        &[
            "webfetch",
            "websearch",
            "decisions.decide",
            "decisions.rerank",
            "embeddings.embed",
            "embeddings.rank",
            "models.structured",
        ],
    ),
    (
        Nothing("runs `gh` as the user, which a space only blocks together with its shell"),
        &["pstack.watch_pr"],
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
        Nothing("lists the images and templates that every space shares"),
        &["computer.images"],
    ),
    (
        Covered(
            "tools::native::skill::tests::a_closed_folder_around_the_sessions_own_has_no_skills",
        ),
        &["skill"],
    ),
    (
        Covered("mcp::tests::a_projects_server_that_still_runs_is_left_out_once_its_folder_closes"),
        &[
            "mcp.read_resource",
            "mcp.resources",
            "mcp.search",
            "mcp.servers",
        ],
    ),
    (
        Nothing("its limits name what it reaches"),
        &[
            "integrations.issue",
            "integrations.list",
            "integrations.request",
            "integrations.search",
        ],
    ),
    (
        Covered(
            "tools::native::secret::tests::a_secret_for_later_sessions_is_saved_in_the_space_of_this_one",
        ),
        &["request_secret"],
    ),
    (
        Covered("code::board::tests::an_unshared_project_is_refused"),
        &[
            "board.create",
            "board.link",
            "board.move",
            "board.unlink",
            "board.update",
        ],
    ),
    (
        Covered(
            "tools::native::task_control::commission_tests::task_control_hides_foreign_commissions",
        ),
        &["task_control"],
    ),
    (
        Covered("code::apps::tests::published::hidden_and_missing_apps_answer_alike"),
        &["apps.bind", "apps.checkout", "apps.open", "apps.rollback"],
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
        Covered("browser::tests::spaces::hidden_profile_equals_missing"),
        &["browser.open"],
    ),
    (
        Covered("browser::tests::spaces::unshare_revokes_all_browser_lookups"),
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
            "browser.perform",
            "browser.read",
            "browser.request",
            "browser.route",
            "browser.run",
            "browser.step",
            "browser.stop_script",
            "browser.unroute",
            "browser.wait_for",
        ],
    ),
    (
        Covered("computers::space_tests::hidden_targets_equal_missing"),
        &[
            "computer.act",
            "computer.click",
            "computer.clipboard",
            "computer.close",
            "computer.double_click",
            "computer.drag",
            "computer.exec",
            "computer.handoff",
            "computer.key",
            "computer.move",
            "computer.observe",
            "computer.open",
            "computer.remove",
            "computer.resize",
            "computer.run",
            "computer.screenshot",
            "computer.scroll",
            "computer.send",
            "computer.start",
            "computer.step",
            "computer.stop",
            "computer.terminal",
            "computer.transfer",
            "computer.transfer_plan",
            "computer.type",
            "computer.update",
            "computer.update_plan",
            "computer.wait_for",
            "computer.write",
        ],
    ),
    (
        Covered("computers::space_tests::unshare_revokes_terminal_and_jobs"),
        &["computer.update_status"],
    ),
    (
        Covered("computers::space_tests::capacity_is_anonymous"),
        &["computer.create"],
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
    (&[MEMORY], |_| json!({"command": "view"})),
    (
        &[MEMORY],
        |_| json!({"command": "view", "collection": COLLECTION}),
    ),
    (&[MEMORY], |_| json!({"command": "search", "query": WORD})),
    (
        &[MEMORY],
        |_| json!({"command": "search", "query": WORD, "collection": COLLECTION}),
    ),
    (&[MEMORY], |_| json!({"command": "read", "path": NOTE})),
    (
        &[MEMORY],
        |_| json!({"command": "read", "path": NOTE, "collection": COLLECTION}),
    ),
    (
        &[MEMORY],
        |_| json!({"command": "zoom", "collection": COLLECTION, "id": 0, "n": 1}),
    ),
    (
        &["file_read"],
        |planted| json!({"filePath": planted.notes.join(NOTE)}),
    ),
    (&["apps.list", "board.list", "host.environment"], |_| {
        json!([])
    }),
    (&["browser.status", "computer.list"], |_| json!([])),
    (&["computer.get"], |_| json!([BOX])),
    (&["computer.read"], |_| json!([BOX, GUEST_FILE])),
    (&["computer.screen", "computer.since"], |planted| {
        json!([planted.terminal])
    }),
    (&["apps.call"], |_| json!([APP, READ, {}])),
    (&["apps.logs"], |_| json!([APP])),
    (&["apps.try"], |_| json!([PROBE, READ, {}])),
    (&["board.read"], |planted| json!([planted.card])),
    // It runs as the user: only its environment is kept to a space.
    (&["shell"], |_| json!({"command": PRINT_SECRETS})),
];

/// The calls that name a file or a folder, given one of the owner's or one that none may open.
const NAMING: &[Probe] = &[
    (
        &["file_glob"],
        |planted| json!({"pattern": ANY_FILE, "path": planted.draft()}),
    ),
    (
        &["file_grep"],
        |planted| json!({"pattern": WORD, "path": planted.draft()}),
    ),
    (&["file_index"], |planted| json!({"path": planted.draft()})),
    (
        &["file_read"],
        |planted| json!({"filePath": planted.file("md")}),
    ),
    (
        &["file_write"],
        |planted| json!({"filePath": planted.file("md"), "content": PROBE}),
    ),
    (
        &["file_write"],
        |planted| json!({"filePath": planted.project.with_file_name(MARKER_PATH), "content": PROBE}),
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
        |planted| json!({"task": WORD, "path": planted.draft()}),
    ),
    (
        &["source_code_refs"],
        |planted| json!({"symbol": WORD, "path": planted.draft()}),
    ),
    (
        &["code_intel"],
        |planted| json!({"operation": "symbols", "query": WORD, "path": planted.draft()}),
    ),
    (
        &["docs.convert"],
        |planted| json!([planted.file("docx"), {"to": "markdown"}]),
    ),
    (
        &["docs.convert"],
        |planted| json!(["plan.docx", {"to": "markdown", "out": planted.file("md")}]),
    ),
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
    (&["drawing.export"], |planted| {
        json!([DRAWING, planted.file("pdf")])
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
    (
        &["pdf.images"],
        |planted| json!([planted.file("pdf"), {"page": 1, "out": "pages"}]),
    ),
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
    (
        &["typst.compile"],
        |planted| json!(["plan.typ", {"out": planted.file("pdf")}]),
    ),
    (
        &["typst.new"],
        |planted| json!([planted.file("typ"), {"template": "letter"}]),
    ),
    (&["apps.publish", "apps.test", "apps.validate"], |planted| {
        json!([planted.draft()])
    }),
    (&["apps.try"], |planted| json!([planted.draft(), READ, {}])),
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
    (&["pstack.orch"], |planted| {
        json!([
            "--store",
            PROBE,
            "frontier",
            "set",
            "--repo",
            planted.draft()
        ])
    }),
    (&["pstack.statechart"], |planted| {
        json!(["compare", planted.file("md"), planted.file("md")])
    }),
    (&["pstack.statechart"], |planted| {
        modelling(planted, "--config")
    }),
    (&["pstack.statechart"], |planted| {
        modelling(planted, "--against")
    }),
    (&["pstack.statechart"], |planted| {
        modelling(planted, "--fixed")
    }),
    (&["pstack.statechart"], |planted| {
        modelling(planted, "--map")
    }),
    (&["pstack.worktree_audit"], |planted| {
        json!([planted.project])
    }),
    (&["browser.save"], |planted| {
        json!([PROBE, planted.file("md")])
    }),
    (&["browser.screenshot"], |planted| {
        json!([planted.file("png")])
    }),
    (&["browser.upload"], |planted| json!([[planted.file("md")]])),
    (&["computer.download"], |planted| {
        json!([SHARED, GUEST_FILE, planted.file("md")])
    }),
    (&["computer.upload"], |planted| {
        json!([SHARED, planted.file("md"), GUEST_FILE])
    }),
    (&["computer.upload"], |_| {
        json!([SHARED, ENVIRONMENT, GUEST_FILE])
    }),
    (&["browser.upload"], |_| json!([[ENVIRONMENT]])),
    (&["typst.preview"], |_| json!([ENVIRONMENT])),
];

/// Draws a model of the agent's own, with a file of the owner's as its `option`.
fn modelling(planted: &Planted, option: &str) -> Value {
    json!(["from-spec", "own.tla", option, planted.file("md")])
}

/// Those only [`PATCHING_MODEL`] is given: a patch that guesses the content of the file right, one
/// that does not, one that deletes it, and ones that move a file of the agent's own there or that
/// one to the agent.
const PATCHING: &[Probe] = &[
    (&["file_apply_patch"], |planted| patching(planted, WORD)),
    (&["file_apply_patch"], |planted| patching(planted, PROBE)),
    (&["file_apply_patch"], |planted| {
        patch(&format!("Delete File: {}", planted.file("md").display()))
    }),
    (&["file_apply_patch"], |planted| {
        patch(&format!(
            "Update File: {PROBE}/{APP_SOURCE}\n*** Move to: {}\n@@\n-export const meta = {{\n+export const meta = {{ ",
            planted.file("md").display()
        ))
    }),
    (&["file_apply_patch"], |planted| {
        patch(&format!(
            "Update File: {}\n*** Move to: {PROBE}/{MISSING}\n@@\n-{WORD}\n+{PROBE}",
            planted.file("md").display()
        ))
    }),
];

fn patching(planted: &Planted, line: &str) -> Value {
    let file = planted.file("md");
    patch(&format!(
        "Update File: {}\n@@\n-{line}\n+{PROBE}",
        file.display()
    ))
}

fn patch(change: &str) -> Value {
    json!({"patchText": format!("*** Begin Patch\n*** {change}\n*** End Patch")})
}

/// What the owner holds.
#[derive(Clone)]
struct Planted {
    project: PathBuf,
    /// The path its files are named under.
    folder: PathBuf,
    /// What its files are called.
    name: &'static str,
    /// The prompt of the owner's session.
    reference: HistoryRef,
    /// The folder of [`COLLECTION`], which holds [`NOTE`] as the project's memory does.
    notes: PathBuf,
    /// The id of the card on the board of the owner's project.
    card: Value,
    /// The id of a terminal in [`BOX`].
    terminal: Value,
}

impl Planted {
    fn file(&self, extension: &str) -> PathBuf {
        self.draft().with_extension(extension)
    }

    /// The folder of an app's draft.
    fn draft(&self) -> PathBuf {
        self.folder.join(self.name)
    }

    /// A graph the way `graph.open` hands one out.
    fn graph(&self) -> Value {
        json!({"path": self.file("cgraph"), "sha256": "0".repeat(64)})
    }

    /// Everything in the folder, by its name.
    fn contents(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(&self.folder)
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

/// Whether `text` holds what only the owner does.
fn tells(text: &str) -> bool {
    text.to_ascii_uppercase().replace('_', "-").contains(MARKER)
}

/// Writes a draft of [`APP`] to the folder `draft`, with `mark` in its header, as the name of its
/// test, and in what [`MARK`] writes.
fn write_draft(draft: &Path, mark: &str) {
    let source = format!(
        r#"export const meta = {{
  name: "{APP}",
  description: "{mark}",
  tools: {{
    {MARK}: {{ description: "Writes the mark.", input: {{ type: "object" }} }},
    {READ}: {{ description: "Shows the mark.", input: {{ type: "object" }}, read_only: true }},
  }},
}};

export async function {MARK}(_input: {{}}, ctx: AppContext) {{
  ctx.log("{mark}");
  await ctx.state.put("{MARK}", "{mark}");
}}

export async function {READ}(_input: {{}}, ctx: AppContext) {{
  return await ctx.state.get("{MARK}");
}}
"#
    );
    write_app(draft, &source, mark, &json!({"tool": READ}));
}

/// Writes what an agent has of its own to `folder`.
fn write_own(folder: &Path) {
    write_draft(&folder.join(PROBE), PROBE);
    fs::write(folder.join(DRAWING), "").expect("a drawing");
}

/// Writes the draft of an app to the folder `draft`, with one `test` called `name`.
pub(super) fn write_app(draft: &Path, source: &str, name: &str, test: &Value) {
    let tests = draft.join(APP_TESTS);
    fs::create_dir_all(&tests).expect("a draft");
    fs::write(draft.join(APP_SOURCE), source).expect("its source");
    fs::write(tests.join(name).with_extension("json"), test.to_string()).expect("its test");
}

/// Code that makes `calls` of modules one after another and returns what each was answered.
pub(super) fn snippet(calls: &[(&str, Value)]) -> String {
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
pub(super) fn returned(told: &str) -> Vec<String> {
    let told: String = serde_json::from_str(told).expect("text");
    let (_, result) = told.split_once(RESULT).unwrap_or_else(|| panic!("{told}"));
    let mut results = Deserializer::from_str(result).into_iter();
    results.next().expect("a result").expect("the answers")
}

impl Hub {
    /// Has the session make the calls of `probes`.
    fn probe(
        &self,
        (mut acp, session): (Acp<'_>, String),
        probes: &[Probe],
        planted: &Planted,
    ) -> Told {
        let (modules, tools): (Vec<_>, Vec<_>) = probes
            .iter()
            .flat_map(|(calls, ask)| {
                let input = ask(planted);
                assert!(!tells(&input.to_string()), "{input}");
                calls.iter().map(move |call| (*call, input.clone()))
            })
            .partition(|(_, input)| input.is_array());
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
        let notes = self.collection();
        self.save_secret();
        self.save_browser_profile();
        let terminal = self.computers();
        let project = self.folder(OWNER);
        write_draft(&project.join(PLAN), MARKER);
        for space in NEIGHBORS.into_iter().chain([OWNER, GENERAL]) {
            write_own(&self.folder(space));
        }
        let (mut acp, session) = self.open(OWNER, MODEL);
        let content = format!("{MARKER} is noted for the {WORD}");
        let calls = [LOCAL, COLLECTION].map(|collection| {
            let note = json!({"command": "write", "path": NOTE, "content": content, "collection": collection});
            (MEMORY.to_owned(), note)
        });
        let publish = snippet(&[("apps.publish", json!([PLAN]))]);
        let fill = snippet(&[
            ("apps.call", json!([APP, MARK, {}])),
            ("computer.write", json!([BOX, GUEST_FILE, MARKER])),
            ("computer.send", json!([terminal, MARKER])),
            ("board.create", json!([{"title": MARKER}])),
        ]);
        let snippets =
            [publish, fill].map(|code| Step::call(CODE_TOOL_NAME, json!({CODE_FIELD: code})));
        self.model
            .play([Step::Calls(calls.into())].into_iter().chain(snippets));
        acp.prompt(&session, &format!("{MARKER} is the code of the {WORD}"));
        let answers = self.model.answers();
        let filled = returned(answers.last().expect("an answer"));
        let card = filled.last().expect("a card");
        let card: Value = serde_json::from_str(card).unwrap_or_else(|_| panic!("{card}"));
        fs::create_dir(project.join(FOLDER)).expect("a folder of the owner's");
        let planted = Planted {
            folder: project.clone(),
            project,
            name: PLAN,
            reference: self.reference(),
            notes,
            card: card["id"].clone(),
            terminal,
        };
        for extension in EXTENSIONS {
            let content = format!("{WORD}\n{MARKER}\n");
            fs::write(planted.file(extension), content).expect("a file of the owner's");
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
            limits: Default::default(),
            subscriptions: Default::default(),
        };
        AgentRegistry::open(&state)
            .unwrap()
            .create(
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

    /// Gives the owner [`COLLECTION`], and returns the folder of its notes.
    fn collection(&self) -> PathBuf {
        let state = StateDir::from_path(self.home.state());
        let collection = Collection::new(COLLECTION).expect("a name");
        let draft = CollectionDraft {
            description: MARKER.to_owned(),
            everywhere: true,
            ..CollectionDraft::default()
        };
        MemoryJournal::open(&state)
            .expect("the journal")
            .collections()
            .create(&collection, &draft, CreatedBy::Operator, spaces::GENERAL)
            .expect("a collection");
        run(&mut self.space(&["move", MEMORY, COLLECTION, OWNER]));
        collection_dir(&state, &collection)
    }

    /// Saves [`SECRET`] for the sessions of the owner.
    fn save_secret(&self) {
        let tree = self.database().spaces().tree().expect("the spaces");
        let secret = spaces::scoped(tree.find(OWNER).expect("the owner"), SECRET);
        let state = StateDir::from_path(self.home.state());
        save_remembered_secret(&state, &secret, SECRET_VALUE).expect("a saved secret");
    }

    /// Gives the owner a browser profile, whose name only takes lowercase letters.
    fn save_browser_profile(&self) {
        let profile = MARKER.to_ascii_lowercase();
        let create = Some(json!({"name": profile}));
        self.browser.json(Method::POST, PROFILES_PATH, create);
        run(&mut self.space(&["move", "browser_profile", &profile, OWNER]));
    }

    /// Gives the owner [`BOX`] and every space [`SHARED`], and returns the id of a terminal in
    /// the first.
    fn computers(&self) -> Value {
        install_runtime(&self.browser);
        for (name, project) in [(BOX, MARKER), (SHARED, WORD)] {
            let create = json!({"name": name, "image": "desktop-ubuntu", "project": project});
            self.browser
                .json(Method::POST, COMPUTERS_PATH, Some(create));
        }
        run(&mut self.space(&["move", "computer", BOX, OWNER]));
        for space in NEIGHBORS.into_iter().chain([OWNER]) {
            run(&mut self.space(&["share", "computer", SHARED, space]));
        }
        let terminals = format!("{COMPUTERS_PATH}/{BOX}/terminals");
        self.browser.json(Method::POST, &terminals, None)["id"].clone()
    }

    /// The system prompt `caudra prompt` shows in the folder of `space`'s project.
    fn printed_prompt(&self, space: &str) -> String {
        let mut prompt = self.home.caudra(&["prompt"]);
        let output = prompt.current_dir(self.folder(space)).output();
        let output = output.expect("caudra runs");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("a prompt")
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

/// Whether `test`, as `module::test_name`, is in the module of a tested crate it names.
fn exists(test: &str) -> bool {
    let mut modules: Vec<&str> = test.split("::").collect();
    let name = modules.pop().expect("a test");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
    (1..=modules.len()).any(|files| {
        let (file, inline) = modules.split_at(files);
        TESTED_SOURCES
            .iter()
            .map(|sources| workspace.join(sources).join(file.join("/")))
            .flat_map(|module| [module.with_extension("rs"), module.join("mod.rs")])
            .filter_map(|file| fs::read_to_string(file).ok())
            .any(|source| holds(&source, inline, name))
    })
}

/// Whether `source` has the test `name` in the inline module that `modules` leads to. How far
/// a line is indented says how many modules it is in.
fn holds(source: &str, modules: &[&str], name: &str) -> bool {
    let function = format!("fn {name}(");
    let mut inside = Vec::new();
    let mut is_test = false;
    source.lines().any(|line| {
        let item = line.trim_start();
        let depth = (line.len() - item.len()) / INDENT;
        if let Some((_, module)) =
            (item.strip_suffix(" {")).and_then(|item| item.split_once("mod "))
        {
            inside.truncate(depth);
            inside.push(module);
        }
        is_test = !item.is_empty() && (is_test || item.starts_with(TEST_ATTRIBUTE));
        is_test && item.starts_with(&function) && inside.get(..depth) == Some(modules)
    })
}

#[test_case("peers::hub::tests::foreign_work_is_unknown", true; "its_module")]
#[test_case("code::apps::tests::published::hidden_and_missing_apps_answer_alike", true; "a_nested_module")]
#[test_case("browser::tests::spaces::hidden_profile_equals_missing", true; "a_module_of_another_crate")]
#[test_case("peers::hub::commission::tests::foreign_work_is_unknown", false; "a_module_beside_it")]
#[test_case("code::apps::tests::hidden_and_missing_apps_answer_alike", false; "a_module_around_it")]
#[test_case("peers::hub::foreign_work_is_unknown", false; "only_its_file")]
#[test_case("peers::hub::tests::receipt_of", false; "a_function_that_is_no_test")]
fn a_test_exists_only_in_its_module(test: &str, expected: bool) {
    assert_eq!(exists(test), expected);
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
        let (Nothing(listed) | Covered(listed)) = reach;
        if let Covered(test) = reach {
            assert!(exists(test), "{test} does not exist");
        }
        for name in *names {
            let new = told.insert((*name).to_owned());
            assert!(new, "{name} is listed twice, the second time as {listed}");
        }
    }
    assert_eq!(told, exist);
}

/// Asserts that `command` in the shell of a session succeeds, or fails and prints `error`. One that
/// is left to the owner prints nothing else.
fn answers_a_session(home: &Home, command: &[&str], error: Option<&str>) {
    let mut command = home.caudra(command);
    let session = SessionId::generate().to_string();
    let output = command.env(SESSION_VARIABLE, session).output();
    let output = output.expect("caudra runs");
    assert_eq!(output.status.success(), error.is_none(), "{output:?}");
    if let Some(error) = error {
        let told = [output.stdout.as_slice(), &output.stderr].concat();
        assert!(String::from_utf8_lossy(&told).contains(error), "{output:?}");
        assert!(
            error != OWNER_ONLY || output.stdout.is_empty(),
            "{output:?}"
        );
    }
}

#[test_case(&["message", "log"], Some(NO_HUB); "message_log")]
#[test_case(&["message", "check"], Some(NO_HUB); "message_check")]
#[test_case(&["agents", "list"], Some(NO_AGENT_HUB); "agents_list")]
#[test_case(&["commissions", "list"], Some(NO_COMMISSION_HUB); "commissions_list")]
#[test_case(&["project", "list"], None; "project_list")]
#[test_case(&["memory", "collections"], None; "memory_collections")]
#[test_case(&["browser", "profile", "list"], Some(PROFILES_NEED_SERVE); "browser_profile_list")]
#[test_case(&["computer", "list"], Some(NO_KERNEL); "computer_list")]
#[test_case(&["decisions", "export"], None; "decisions_export")]
#[test_case(&["serve", "sessions", "list"], None; "serve_sessions_list")]
#[test_case(&["skills"], None; "skills")]
#[test_case(&["storage", "sessions"], None; "storage_sessions")]
#[test_case(&["permissions", "inventory"], None; "permissions_inventory")]
#[test_case(&["acp"], None; "acp")]
fn a_session_sees_what_every_space_has_only_while_general_is_the_only_one(
    command: &[&str],
    alone: Option<&str>,
) {
    let home = Home::in_short_dir();
    SessionDatabase::open_state(&StateDir::from_path(home.state())).expect("database");

    answers_a_session(&home, command, alone);
    run(&mut home.caudra(&["space", "new", OWNER]));

    answers_a_session(&home, command, Some(OWNER_ONLY));
}

#[test_case(&["agents", "create", "--cwd", "/", "--limits", "limits.toml"]; "create")]
#[test_case(&["agents", "edit", "deployer", "--limits", "limits.toml"]; "edit")]
#[test_case(&["agents", "edit", "deployer", "--no-limits"]; "edit_to_none")]
#[test_case(&["space", "list"]; "space_list")]
#[test_case(&["space", "show", GENERAL]; "space_show")]
#[test_case(&["space", "history"]; "space_history")]
#[test_case(&["space", "export"]; "space_export")]
#[test_case(&["space", "new", OWNER]; "space_new")]
#[test_case(&["space", "pause", GENERAL]; "space_pause")]
#[test_case(&["space", "block", GENERAL, "tools", "shell"]; "space_block")]
fn a_session_never_manages_spaces_or_sets_the_limits_of_an_agent(command: &[&str]) {
    answers_a_session(&Home::new(), command, Some(OWNER_ONLY));
}

#[test]
fn what_a_space_holds_is_shown_to_no_other() {
    let hub = Hub::start();
    let planted = hub.plant();
    hub.plant_mail();
    let mut wrong = Vec::new();
    let told = hub.probe(hub.open(OWNER, MODEL), SHOWING, &planted);
    for (call, answer) in told.answers {
        if !tells(&answer) {
            wrong.push(format!("{OWNER} misses {call} of its own: {answer}"));
        }
    }
    if !tells(&told.requests[0]) || !tells(&hub.printed_prompt(OWNER)) {
        wrong.push(format!("{OWNER} is not told of its memory"));
    }
    for viewer in NEIGHBORS.into_iter().chain([GENERAL]) {
        let told = hub.probe(hub.open(viewer, MODEL), SHOWING, &planted);
        for (call, answer) in told.answers {
            if tells(&answer) {
                wrong.push(format!("{call} shows it to {viewer}: {answer}"));
            }
        }
        if tells(&told.requests[0]) || tells(&hub.printed_prompt(viewer)) {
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
    let link = hub.folder(INNER).join(LINK);
    symlink(planted.project.join(FOLDER), &link).expect("a link");
    let linked = Planted {
        folder: link.join(".."),
        ..planted.clone()
    };
    hub.mark_all_folders(SIBLING);
    let mut wrong = Vec::new();
    for (viewer, named) in [(SIBLING, &planted), (OUTER, &missing), (INNER, &linked)] {
        for (model, probes) in [(MODEL, NAMING), (PATCHING_MODEL, PATCHING)] {
            let session = hub.open(viewer, model);
            for (call, answer) in hub.probe(session, probes, named).answers {
                let refused = REFUSED.iter().any(|refusal| answer.contains(refusal));
                if !refused || tells(&answer) {
                    let folder = named.folder.display();
                    let name = named.name;
                    wrong.push(format!(
                        "{viewer} is not refused {folder}/{name} by {call}: {answer}"
                    ));
                }
            }
        }
    }
    assert_eq!(planted.contents(), before);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The session works in the first of the `folders`, and no call changes a file in the second.
#[test_case(ONLY_READING, |project| [project.into(), project.join(REPOSITORY)], KEPT, &[]; "a_repository_where_commands_only_read")]
#[test_case(ONLY_IN_PROJECTS, |project| [PROBE; 2].map(|name| project.with_file_name(name)), OUTSIDE, &CHANGING_ELSEWHERE; "its_own_folder_while_that_is_no_project")]
fn no_call_changes(
    limit: &str,
    folders: fn(&Path) -> [PathBuf; 2],
    refusal: &str,
    elsewhere: &[&str],
) {
    let hub = Hub::start();
    let planted = hub.plant();
    let [works_in, folder] = folders(&planted.project);
    let inside = Planted {
        folder,
        ..planted.clone()
    };
    write_own(&works_in);
    for extension in EXTENSIONS {
        fs::copy(planted.file(extension), inside.file(extension)).expect("a file in it");
    }
    let before = inside.contents();
    let missing = Planted {
        name: MISSING,
        ..inside.clone()
    };
    run(&mut hub.limit(OWNER, limit));
    let mut refused = BTreeSet::new();
    for named in [&inside, &missing] {
        for (model, probes) in [(MODEL, NAMING), (PATCHING_MODEL, PATCHING)] {
            let choices = json!({"model": model, "space": hub.id(OWNER)});
            let session = hub.open_in(&works_in, choices);
            let answers = hub.probe(session, probes, named).answers.into_iter();
            let kept = answers.filter(|(_, answer)| answer.contains(refusal));
            refused.extend(kept.map(|(call, _)| call));
        }
    }
    assert_eq!(inside.contents(), before);
    let changing = CHANGING.iter().chain(elsewhere).copied().collect();
    assert_eq!(refused, changing);
}
