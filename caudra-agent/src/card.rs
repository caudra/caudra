use std::iter;
use std::path::Path;
use std::sync::Arc;

use caudra_config::{READ_ENTRIES, UiConfig};
use serde::Serialize;
use serde_json::Value;

use crate::BatchToolStatus;
use crate::agent::subagent::STRUCTURED_OUTPUT_TOOL;
use crate::tools::native::html_render;
use crate::tools::native::peers::{
    COMMISSION_NAME as COMMISSION_TOOL_NAME, LIST_NAME as LIST_SESSIONS_TOOL_NAME,
    PUBLISH_NAME as PUBLISH_MESSAGE_TOOL_NAME, READ_NAME as READ_TOPIC_TOOL_NAME,
    SEND_NAME as SEND_MESSAGE_TOOL_NAME, WORK_NAME as WORK_ASSIGNMENT_TOOL_NAME,
};
use crate::tools::native::plan;
use crate::tools::{
    CODE_TOOL_NAME, IMAGE_GENERATE_TOOL_NAME, MEMORY_TOOL_NAME, PYTHON_EXECUTION_TOOL_NAME,
    SHELL_TOOL_NAME, TASK_TOOL_NAME, TOOL_OUTPUT_TOOL_NAME, ToolEffect, VIEW_IMAGE_TOOL_NAME,
};

const REPORT_TOOL_NAME: &str = "report_to_parent";
const TASK_CONTROL_TOOL_NAME: &str = "task_control";

const MARKDOWN_EXTENSIONS: &[&str] = &["md", "markdown", "mdx"];

const EDIT_KEYS: &[&str] = &["file_path", "old_string", "new_string"];

const OUTPUT_SCHEMA_KEY: &str = "output_schema";
/// How many of a schema's fields its summary names before counting the rest.
const SCHEMA_FIELDS_SHOWN: usize = 6;
const REQUIRED_MARK: &str = "*";
const ARRAY_MARK: &str = "[]";
const OBJECT_MARK: &str = "{}";
const SCHEMA_FIELD_SEPARATOR: &str = ", ";

/// The tools whose streaming body is a source the call carries entire rather
/// than a file it names, and whether the header is a summary of that same
/// source. All three draw the body as numbered lines whole, so it is rendered
/// here the way the settled card renders it and never through the window
/// their output is drawn in, and it does not move when the call stamps the
/// same value at dispatch.
///
/// A command's header is its own first line with the newlines spent as
/// spaces, so an open card defers it to the body about to spell it out. A
/// generation's header is the file it writes, which its prompt never repeats,
/// so the row keeps it and the prompt is drawn beneath. That is also why an
/// image prompt belongs here at all despite being prose: what makes the group
/// is that the argument *is* the call, so the reader watches one body from
/// the first token to the settled card.
const LIVE_SCRIPT_TOOLS: &[(&str, bool)] = &[
    (SHELL_TOOL_NAME, true),
    (PYTHON_EXECUTION_TOOL_NAME, true),
    (CODE_TOOL_NAME, true),
    (IMAGE_GENERATE_TOOL_NAME, false),
];
/// A delegation is the one member whose live body is not what its settled card
/// draws: the prompt arrives while the subagent works, and the answer replaces
/// it on `ToolDone`. The two are different documents rather than one drawn
/// twice, so the swap is the card reporting progress, not the flicker the rule
/// against a mismatched live draw exists to prevent. Leave it.
const LIVE_MARKDOWN_TOOLS: &[&str] = &[
    MEMORY_TOOL_NAME,
    plan::NAME,
    TASK_TOOL_NAME,
    REPORT_TOOL_NAME,
];
pub const WRITING_PROMPT: &str = "Writing prompt";
pub const WRITING_COMMAND: &str = "Writing command";
pub const WRITING_SCRIPT: &str = "Writing script";
pub const WRITING_CODE: &str = "Writing code";
pub const WRITING_BRIEF: &str = "Writing brief";
pub const WRITING_REPORT: &str = "Writing report";
/// What a call is doing while the model still writes its arguments, for the
/// tools whose arguments take long enough to watch arrive. Every other tool
/// keeps its present verb: its arguments are over before a stage could be
/// read, and a generic "Writing" would pass for a file write.
const DRAFTING_LABELS: &[(&str, &str)] = &[
    (IMAGE_GENERATE_TOOL_NAME, WRITING_PROMPT),
    (SHELL_TOOL_NAME, WRITING_COMMAND),
    (PYTHON_EXECUTION_TOOL_NAME, WRITING_SCRIPT),
    (CODE_TOOL_NAME, WRITING_CODE),
    (TASK_TOOL_NAME, WRITING_BRIEF),
    (REPORT_TOOL_NAME, WRITING_REPORT),
];
/// What separates a server or namespace from the tool it qualifies.
const QUALIFIER: [char; 3] = ['_', '.', '-'];

/// How a tool names itself on a compact row. The `name> ` prefix is gone
/// there, so the label is what identifies the call, and `header_keys` are the
/// inputs the row already shows elsewhere -- in the header text, or in the
/// annotation a timeout or a workdir is named by -- so the `[k=v]` suffix can
/// skip them.
/// Tools missing from the table fall back to their registered name.
///
/// The label is inflected, so the row says what the call is doing rather than
/// only what it is. `memory` and `sessions` keep a noun in all three slots:
/// their verb is the sub-command, which the `[k=v]` suffix already shows.
pub struct CompactTool {
    pub sigil: char,
    pub plain: &'static str,
    pub present: &'static str,
    pub past: &'static str,
    pub header_keys: &'static [&'static str],
}

/// Which form of a tool's name a row wants. The past tense asserts the call
/// happened, so anything that has not finished well uses the plain verb.
#[derive(Clone, Copy)]
pub enum Tense {
    Plain,
    Present,
    Past,
}

impl CompactTool {
    pub fn label(&self, tense: Tense) -> &'static str {
        match tense {
            Tense::Plain => self.plain,
            Tense::Present => self.present,
            Tense::Past => self.past,
        }
    }
}

impl From<BatchToolStatus> for Tense {
    fn from(status: BatchToolStatus) -> Self {
        match status {
            BatchToolStatus::Running => Self::Present,
            BatchToolStatus::Success => Self::Past,
            BatchToolStatus::Drafting
            | BatchToolStatus::Pending
            | BatchToolStatus::AwaitingApproval
            | BatchToolStatus::Error => Self::Plain,
        }
    }
}

/// Plain, present, past — the order a verb is usually taught in. Named rather
/// than written into the table so each row stays one line, and because the
/// irregular forms are the point: a suffix rule would say "Writed" and "Runned".
pub type Inflection = (&'static str, &'static str, &'static str);

pub const READ: Inflection = ("Read", "Reading", "Read");
const FIND: Inflection = ("Find", "Finding", "Found");
const GREP: Inflection = ("Grep", "Grepping", "Grepped");
const WRITE: Inflection = ("Write", "Writing", "Wrote");
const EDIT: Inflection = ("Edit", "Editing", "Edited");
const PATCH: Inflection = ("Patch", "Patching", "Patched");
const INDEX: Inflection = ("Index", "Indexing", "Indexed");
const SEARCH: Inflection = ("Search", "Searching", "Searched");
const FETCH: Inflection = ("Fetch", "Fetching", "Fetched");
const RETRIEVE: Inflection = ("Retrieve output", "Retrieving output", "Retrieved output");
pub const RUN: Inflection = ("Run", "Running", "Ran");
const COMPUTE: Inflection = ("Compute", "Computing", "Computed");
const INSPECT: Inflection = ("Inspect", "Inspecting", "Inspected");
const DELEGATE: Inflection = ("Delegate", "Delegating", "Delegated");
const BATCH: Inflection = ("Batch", "Batching", "Batched");
const UPDATE: Inflection = ("Update", "Updating", "Updated");
const LOAD_SKILL: Inflection = ("Load skill", "Loading skill", "Skill loaded");
const ASK: Inflection = ("Ask", "Asking", "Asked");
const REPORT: Inflection = ("Report", "Reporting", "Reported");
const RETURN_RESULT: Inflection = ("Return result", "Returning result", "Returned result");
const VIEW: Inflection = ("View", "Viewing", "Viewed");
pub const DRAW: Inflection = ("Generate image", "Generating image", "Generated image");
/// A store reached by sub-command. The verb is the `command` argument, which
/// the `[k=v]` suffix already shows, so the row names the store instead.
const LOCATE: Inflection = ("Locate", "Locating", "Located");
const TRACE: Inflection = ("Trace", "Tracing", "Traced");
const MEMORY: Inflection = ("Memory", "Memory", "Memory");
const SESSIONS: Inflection = ("Sessions", "Sessions", "Sessions");
const PEERS: Inflection = ("Peers", "Peers", "Peers");
const JOBS: Inflection = ("Jobs", "Jobs", "Jobs");

const LIST_ACTION: Inflection = ("list", "listing", "listed");
const CHECK_ACTION: Inflection = ("check", "checking", "checked");

/// The verbs the header of a tool reached by sub-command opens with. It is the
/// one case where the label cannot carry the tense, because the verb is an
/// argument and varies per call; the header carries it instead, and the tool
/// emits the plain form once for the row to conjugate.
pub const SUBCOMMANDS: &[(&str, &[(&str, Inflection)])] = &[
    (
        MEMORY_TOOL_NAME,
        &[
            ("view", ("view", "viewing", "viewed")),
            ("zoom", ("zoom", "zooming", "zoomed")),
            ("search", ("search", "searching", "searched")),
            ("read", ("read", "reading", "read")),
            ("write", ("write", "writing", "wrote")),
            ("delete", ("delete", "deleting", "deleted")),
        ],
    ),
    (
        TASK_CONTROL_TOOL_NAME,
        &[
            ("list", LIST_ACTION),
            ("status", CHECK_ACTION),
            ("cancel", ("cancel", "cancelling", "cancelled")),
            (
                "background",
                ("background", "backgrounding", "backgrounded"),
            ),
        ],
    ),
];

/// Header keys are matched ignoring case and underscores, so one spelling
/// covers Workcell's camelCase wire names and the snake_case the legacy tools
/// still carry in restored sessions.
/// A sigil names its tool, because the label beside it already names the
/// operation: family-coding both spends the only per-tool identifier on what
/// the row repeats two columns right. Families survive only where the tools
/// really are one tool with several verbs — the source-code graph, the two stores,
/// and the cold members of read and write.
pub const COMPACT_TOOLS: &[(&str, CompactTool)] = &[
    tool_row("file_read", '→', READ, &["file_path"]),
    tool_row("file_glob", '✱', FIND, &["pattern", "path"]),
    tool_row("file_grep", '⌕', GREP, &["pattern", "path"]),
    tool_row("file_write", '←', WRITE, &["file_path", "content"]),
    tool_row("file_edit", '✎', EDIT, EDIT_KEYS),
    tool_row("file_apply_patch", '±', PATCH, &["patch_text"]),
    tool_row("file_index", '≡', INDEX, &["path"]),
    tool_row("websearch", '◈', SEARCH, &["query"]),
    tool_row("webfetch", '↓', FETCH, &["url"]),
    tool_row(TOOL_OUTPUT_TOOL_NAME, '↩', RETRIEVE, &[]),
    tool_row("shell", '$', RUN, &["command", "timeoutSec", "workdir"]),
    tool_row("python_execution", 'λ', COMPUTE, &["code", "timeoutSec"]),
    tool_row("source_code_context", '◇', LOCATE, &["task", "path"]),
    tool_row("source_code_refs", '◇', TRACE, &["symbol", "path"]),
    tool_row(
        "code_intel",
        '◇',
        LOCATE,
        &["operation", "symbol", "query", "path", "line", "column"],
    ),
    tool_row("execution_environment", '⌂', INSPECT, &[]),
    // `model` is what the caller asked for, often a short name; the header
    // names the model the subagent actually runs on instead.
    tool_row("task", '❖', DELEGATE, &["prompt", "description", "model"]),
    // `action` is folded by name for the reason `memory` folds `command`.
    tool_row(TASK_CONTROL_TOOL_NAME, '◷', JOBS, &["action", "task_id"]),
    tool_row("batch", '⇶', BATCH, &["invocations"]),
    tool_row("todo_write", '✓', UPDATE, &["todos"]),
    tool_row("skill", '→', LOAD_SKILL, &["name"]),
    tool_row("question", '?', ASK, &["questions"]),
    tool_row(
        "request_secret",
        '*',
        ASK,
        &["name", "label", "reason", "placeholder"],
    ),
    tool_row(
        REPORT_TOOL_NAME,
        '↑',
        REPORT,
        &["title", "message", "blocked"],
    ),
    tool_row(STRUCTURED_OUTPUT_TOOL, '↵', RETURN_RESULT, &[]),
    // `command` is folded by name rather than left to the containment check,
    // because the header spells the verb in a tense the argument never had.
    tool_row(
        "memory",
        '▤',
        MEMORY,
        &["content", "command", "path", "query", "id", "n"],
    ),
    tool_row("sessions", '▤', SESSIONS, &[]),
    tool_row(LIST_SESSIONS_TOOL_NAME, '⇄', PEERS, &[]),
    tool_row(SEND_MESSAGE_TOOL_NAME, '⇄', PEERS, &["text"]),
    tool_row(PUBLISH_MESSAGE_TOOL_NAME, '⇄', PEERS, &["text"]),
    tool_row(READ_TOPIC_TOOL_NAME, '⇄', PEERS, &[]),
    tool_row(
        WORK_ASSIGNMENT_TOOL_NAME,
        '⇄',
        PEERS,
        &["action", "work", "summary", "reason"],
    ),
    tool_row(
        COMMISSION_TOOL_NAME,
        '⇄',
        PEERS,
        &[
            "action",
            "commission",
            "target",
            "text",
            "note",
            "result",
            "reason",
        ],
    ),
    tool_row("view_image", '→', VIEW, &["path"]),
    tool_row("image_generate", '←', DRAW, &["out", "prompt"]),
];

const fn tool_row(
    tool: &'static str,
    sigil: char,
    (plain, present, past): Inflection,
    header_keys: &'static [&'static str],
) -> (&'static str, CompactTool) {
    (
        tool,
        CompactTool {
            sigil,
            plain,
            present,
            past,
            header_keys,
        },
    )
}

/// The row a tool answers to, with the name it is tabled under. A tool
/// reaching the UI qualified still deserves its row: the same call wrapped by
/// an MCP server arrives as `mcp_File_read`, and an exact match would hand it
/// the fallback sigil, its own name in place of a label, and an empty
/// `header_keys` that repeats the whole header back in brackets. Leading
/// segments are dropped one at a time rather than the name matched as a bare
/// suffix, so the qualifier has to end where the tool name begins and an
/// unrelated `myfile_read` cannot pass for `file_read`.
pub fn compact_row(name: &str) -> Option<(&'static str, &'static CompactTool)> {
    qualifier_suffixes(name)
        .find_map(|rest| COMPACT_TOOLS.iter().find(|(tool, _)| same_key(tool, rest)))
        .map(|(tool, entry)| (*tool, entry))
}

/// The name, then the name with each leading qualifier segment dropped in
/// turn. Longest first, so a row matching the whole name beats one matching a
/// tail of it.
fn qualifier_suffixes(name: &str) -> impl Iterator<Item = &str> {
    iter::successors(Some(name), |rest| {
        rest.split_once(QUALIFIER).map(|(_, tail)| tail)
    })
}

/// Whether `name` is the tool `pattern` names, matched the way the compact
/// table matches its rows. Config lists a tool by its bare name, and the call
/// may still arrive qualified by the server that wrapped it.
pub fn names_tool(pattern: &str, name: &str) -> bool {
    qualifier_suffixes(name).any(|rest| same_key(pattern, rest))
}

pub fn compact_tool(name: &str) -> Option<&'static CompactTool> {
    compact_row(name).map(|(_, entry)| entry)
}

/// Whether a write to `path` is drawn as the document it is rather than as its
/// source. A markdown file's rendering *is* what the write produced, so the
/// gutter costs the thing the card is for.
pub fn renders_as_markdown(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            MARKDOWN_EXTENSIONS
                .iter()
                .any(|md| ext.eq_ignore_ascii_case(md))
        })
}

pub fn same_key(left: &str, right: &str) -> bool {
    let normalize = |key: &str| {
        key.chars()
            .filter(|c| *c != '_')
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    normalize(left) == normalize(right)
}

/// Whether this tool's streaming body is a script, which an open card draws
/// whole rather than through the window its output is given, and whether the
/// header summarises that same script. `None` for every tool whose live body
/// is neither.
pub fn live_script(tool_name: &str) -> Option<bool> {
    LIVE_SCRIPT_TOOLS
        .iter()
        .find(|(known, _)| names_tool(known, tool_name))
        .map(|(_, names_header)| *names_header)
}

pub fn draws_live_script(tool_name: &str) -> bool {
    live_script(tool_name).is_some()
}

pub fn drafting_label(tool: &str) -> Option<&'static str> {
    DRAFTING_LABELS
        .iter()
        .find(|(known, _)| names_tool(known, tool))
        .map(|(_, label)| *label)
}

pub fn is_collapsible(effect: ToolEffect, tool: &str) -> bool {
    effect.is_collapsible() || tool == SHELL_TOOL_NAME
}

pub fn is_write(effect: ToolEffect, tool: &str) -> bool {
    effect == ToolEffect::Mutating && !is_collapsible(effect, tool)
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LiveBody {
    Script,
    Markdown,
    /// A returned result, which the agent lays out as JSON while it arrives.
    Json,
}

/// How a still-arriving body is drawn, `None` for numbered lines.
pub fn live_body(tool: &str, header: &str) -> Option<LiveBody> {
    if draws_live_script(tool) {
        Some(LiveBody::Script)
    } else if names_tool(STRUCTURED_OUTPUT_TOOL, tool) {
        Some(LiveBody::Json)
    } else if draws_live_markdown(tool, header) {
        Some(LiveBody::Markdown)
    } else {
        None
    }
}

/// A tabled tool's verb in each form a card's header takes.
#[derive(Debug, Serialize)]
pub struct CardVerbs {
    pub plain: &'static str,
    pub present: &'static str,
    pub past: &'static str,
}

#[derive(Debug, Serialize)]
pub struct CardHints<'a> {
    pub collapsed: bool,
    pub compact: bool,
    pub write: bool,
    pub row: bool,
    pub live: Option<LiveBody>,
    pub label: &'a str,
    /// The compact-table row the tool answers to, `None` for a tool with no
    /// row, such as one an MCP server brought.
    pub family: Option<&'static str>,
    pub verbs: Option<CardVerbs>,
    /// Whether the body is drawn in a window that follows its tail.
    pub window: bool,
}

/// What a card's header leads with: what the tool is writing while its
/// arguments arrive, else its row's verb in `tense`, else its own name.
pub fn label(tool: &str, tense: Tense, drafting: bool) -> &str {
    drafting
        .then(|| drafting_label(tool))
        .flatten()
        .unwrap_or_else(|| compact_tool(tool).map_or(tool, |entry| entry.label(tense)))
}

impl From<&UiConfig> for CardPolicy {
    fn from(ui: &UiConfig) -> Self {
        Self {
            always_collapsed: ui.always_collapsed.clone().into(),
            scroll_card_lines: ui.scroll_card_lines,
            ..Self::default()
        }
    }
}

/// Whether a still-arriving body is drawn as the document it is rather than as
/// its source. A tool that settles to rendered markdown says so by name, since
/// its header is a sub-command or an opaque reference and has no extension to
/// read; everything else is judged by the path the header has spelled so far.
pub fn draws_live_markdown(tool_name: &str, header: &str) -> bool {
    LIVE_MARKDOWN_TOOLS
        .iter()
        .any(|known| names_tool(known, tool_name))
        || renders_as_markdown(header)
}

/// The tools whose body reports on work rather than being the work, and is
/// long, arrives over time, or both. They are drawn in a fixed window that
/// follows the tail rather than abridged with a notice offering the rest.
///
/// A write is deliberately absent. Its body is the file it wrote, so a window
/// on the tail hides the head of what it just did, which is the part worth
/// reading.
///
/// `python_execution` is no longer offered and stays only for the cards of
/// restored sessions, which drew its output in a window too.
const SCROLL_CARD_TOOLS: &[&str] = &[
    SHELL_TOOL_NAME,
    CODE_TOOL_NAME,
    PYTHON_EXECUTION_TOOL_NAME,
    TASK_TOOL_NAME,
];

/// What the reader's configuration and view mode say about a tool. Carried
/// with the limits rather than looked up at the card, because a batch child is
/// the same call without a card of its own and has to answer these the same
/// way or the two drift.
#[derive(Clone, Default)]
pub struct CardPolicy {
    pub always_collapsed: Arc<[String]>,
    pub scroll_card_lines: u32,
    /// Whether the reader asked for one row per call. Held here so a child
    /// folds by the same answer its own card would give.
    pub compact: bool,
    /// Whether the reader asked for the whole transcript open. A card small
    /// enough to draw entire answers to it the way it answers a click.
    pub expanded: bool,
}

impl CardPolicy {
    pub fn hints<'a>(
        &self,
        tool: &'a str,
        effect: ToolEffect,
        header: &str,
        tense: Tense,
        drafting: bool,
    ) -> CardHints<'a> {
        let live = live_body(tool, header);
        let tabled = compact_row(tool);
        CardHints {
            collapsed: self.stays_collapsed(tool, effect),
            compact: self.compact,
            write: is_write(effect, tool),
            row: self.draws_as_row(tool, effect),
            live,
            label: label(tool, tense, drafting),
            family: tabled.map(|(family, _)| family),
            verbs: tabled.map(|(_, entry)| CardVerbs {
                plain: entry.plain,
                present: entry.present,
                past: entry.past,
            }),
            window: self.scrolls(tool),
        }
    }

    /// Whether no view mode opens this call's body. An entry names a tool,
    /// except one of [`READ_ENTRIES`], which names only the calls of a tool
    /// that read, so the effect the call ran with is asked as well.
    pub fn stays_collapsed(&self, tool: &str, effect: ToolEffect) -> bool {
        let reads = effect.is_collapsible();
        self.always_collapsed.iter().any(|pattern| {
            match READ_ENTRIES.iter().find(|(entry, _)| pattern == entry) {
                Some((_, of)) => reads && names_tool(of, tool),
                None => names_tool(pattern, tool),
            }
        })
    }

    /// Whether this call's card is drawn as a row in every view: one no mode
    /// opens, or a picture's, which rests open under its row so a click there
    /// can fold it.
    pub fn draws_as_row(&self, tool: &str, effect: ToolEffect) -> bool {
        self.stays_collapsed(tool, effect)
            || PICTURE_ROW_TOOLS
                .iter()
                .any(|known| names_tool(known, tool))
    }

    /// Whether this tool's body is drawn in a fixed window rather than
    /// abridged to a budget.
    pub fn scrolls(&self, tool: &str) -> bool {
        self.scroll_card_lines > 0
            && SCROLL_CARD_TOOLS
                .iter()
                .any(|known| names_tool(known, tool))
    }

    pub fn window(&self, tool: &str, offset: usize, follow: bool) -> Option<ScrollWindow> {
        self.scrolls(tool).then_some(ScrollWindow {
            height: self.scroll_card_lines as usize,
            offset,
            follow,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ScrollWindow {
    pub height: usize,
    pub offset: usize,
    pub follow: bool,
}

impl ScrollWindow {
    /// The half-open range of `total` lines this window shows. Following
    /// takes the tail; a paused window is clamped so a body that shrank
    /// cannot leave it pointing past the end.
    pub fn range(self, total: usize) -> (usize, usize) {
        let height = self.height.min(total);
        let max_start = total - height;
        let start = if self.follow {
            max_start
        } else {
            self.offset.min(max_start)
        };
        (start, start + height)
    }
}

/// The schema a `task` call asked its result in, when it asked for one.
pub fn output_schema<'a>(tool: &str, raw_input: Option<&'a Value>) -> Option<&'a Value> {
    raw_input
        .filter(|_| names_tool(TASK_TOOL_NAME, tool))?
        .get(OUTPUT_SCHEMA_KEY)
        .filter(|schema| schema.is_object())
}

/// The fields a schema's result carries, in the order it declares them:
/// `answer*, files[], meta{}`, a required one starred, a list or an object
/// marked by its brackets, and the rest counted past the first few. `None`
/// for a schema that names no fields.
pub fn schema_fields(schema: &Value) -> Option<String> {
    let properties = schema
        .get("properties")?
        .as_object()
        .filter(|properties| !properties.is_empty())?;
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut fields: Vec<String> = properties
        .iter()
        .take(SCHEMA_FIELDS_SHOWN)
        .map(|(name, field)| {
            let shape = match field.get("type").and_then(Value::as_str) {
                Some("array") => ARRAY_MARK,
                Some("object") => OBJECT_MARK,
                _ => "",
            };
            let mark = match required.contains(&name.as_str()) {
                true => REQUIRED_MARK,
                false => "",
            };
            format!("{name}{shape}{mark}")
        })
        .collect();
    let hidden = properties.len().saturating_sub(SCHEMA_FIELDS_SHOWN);
    if hidden > 0 {
        fields.push(format!("+{hidden} more"));
    }
    Some(fields.join(SCHEMA_FIELD_SEPARATOR))
}

/// The tools whose card is a row with its picture under it, folded and opened
/// from that row the way a read's is, rather than a card that rests open with
/// no row to fold back to.
const PICTURE_ROW_TOOLS: &[&str] = &[VIEW_IMAGE_TOOL_NAME, html_render::NAME];

#[cfg(test)]
mod tests {
    use caudra_config::UiConfig;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        CardPolicy, Inflection, LiveBody, READ, RUN, STRUCTURED_OUTPUT_TOOL, TASK_TOOL_NAME, Tense,
        WRITING_COMMAND,
    };
    use crate::tools::ToolEffect;

    const UNTABLED_TOOL: &str = "render_chart";

    #[test_case((); "html_render_rests_open")]
    fn renders_rest_open(_: ()) {
        let hints = CardPolicy::default().hints(
            super::html_render::NAME,
            ToolEffect::Isolated,
            "Preview",
            Tense::Past,
            false,
        );
        assert!(hints.row);
        assert!(!hints.collapsed);
    }

    #[test_case("file_read", ToolEffect::ReadOnly, "file_read", true, false; "configured_read")]
    #[test_case("file_read", ToolEffect::ReadOnly, "file_write", false, false; "unconfigured_read")]
    #[test_case("memory", ToolEffect::ReadOnly, "memory_read", true, false; "read_only_action")]
    #[test_case("memory", ToolEffect::Mutating, "memory_read", false, true; "mutating_action")]
    #[test_case("shell", ToolEffect::Mutating, "file_read", false, false; "shell_is_not_a_write")]
    fn hints_follow_ui_configuration(
        tool: &str,
        effect: ToolEffect,
        configured: &str,
        collapsed: bool,
        write: bool,
    ) {
        let ui = UiConfig {
            always_collapsed: vec![configured.into()],
            ..UiConfig::default()
        };
        let policy = CardPolicy::from(&ui);
        let hints = policy.hints(tool, effect, tool, Tense::Present, false);
        assert_eq!(hints.collapsed, collapsed);
        assert_eq!(hints.row, collapsed);
        assert_eq!(hints.write, write);
    }

    #[test_case("file_read", Some("file_read"), Some(READ), false; "a_tabled_tool")]
    #[test_case("shell", Some("shell"), Some(RUN), true; "a_tool_drawn_in_a_window")]
    #[test_case("mcp__files__file_read", Some("file_read"), Some(READ), false; "a_qualified_name_answers_to_its_row")]
    #[test_case(UNTABLED_TOOL, None, None, false; "a_tool_without_a_row")]
    fn hints_name_the_row_a_tool_answers_to(
        tool: &str,
        family: Option<&str>,
        verbs: Option<Inflection>,
        window: bool,
    ) {
        let hints = CardPolicy::from(&UiConfig::default()).hints(
            tool,
            ToolEffect::Unknown,
            tool,
            Tense::Present,
            false,
        );
        assert_eq!(hints.family, family);
        assert_eq!(
            hints
                .verbs
                .map(|verbs| (verbs.plain, verbs.present, verbs.past)),
            verbs
        );
        assert_eq!(hints.window, window);
    }

    #[test_case(json!({"properties": {"answer": {"type": "string"}, "files": {"type": "array"}, "meta": {"type": "object"}}, "required": ["answer", "files"]}) => Some("answer*, files[]*, meta{}".to_owned()) ; "required_lists_and_objects_are_marked")]
    #[test_case(json!({"properties": {"a": {}, "b": {}, "c": {}, "d": {}, "e": {}, "f": {}, "g": {}, "h": {}}}) => Some("a, b, c, d, e, f, +2 more".to_owned()) ; "the_rest_are_counted")]
    #[test_case(json!({"type": "object"}) => None ; "no_fields")]
    #[test_case(json!({"properties": {}}) => None ; "empty_fields")]
    fn a_schema_is_summed_up_by_its_fields(schema: Value) -> Option<String> {
        super::schema_fields(&schema)
    }

    #[test_case(TASK_TOOL_NAME, json!({"output_schema": {"type": "object"}}) => true ; "a_structured_task")]
    #[test_case(TASK_TOOL_NAME, json!({"output_schema": "object"}) => false ; "a_schema_that_is_not_one")]
    #[test_case(TASK_TOOL_NAME, json!({"prompt": "p"}) => false ; "a_plain_task")]
    #[test_case("shell", json!({"output_schema": {}}) => false ; "another_tool")]
    fn only_a_task_asks_for_an_output_schema(tool: &str, raw: Value) -> bool {
        super::output_schema(tool, Some(&raw)).is_some()
    }

    #[test_case(STRUCTURED_OUTPUT_TOOL => Some(LiveBody::Json) ; "a_returned_result_is_json")]
    #[test_case("shell" => Some(LiveBody::Script) ; "a_command_is_a_script")]
    #[test_case(TASK_TOOL_NAME => Some(LiveBody::Markdown) ; "a_brief_is_markdown")]
    #[test_case("file_write" => None ; "a_file_is_numbered_lines")]
    fn a_live_body_is_drawn_as_its_card_settles(tool: &str) -> Option<LiveBody> {
        super::live_body(tool, "")
    }

    #[test_case("shell", Tense::Present, true, WRITING_COMMAND; "what_a_drafted_call_is_writing")]
    #[test_case("file_read", Tense::Plain, true, READ.0; "the_plain_verb_of_a_tool_that_drafts_nothing")]
    #[test_case("file_read", Tense::Past, false, READ.2; "the_form_its_tense_asks")]
    #[test_case(UNTABLED_TOOL, Tense::Plain, true, UNTABLED_TOOL; "its_own_name_without_a_row")]
    fn a_label_is_the_drafting_one_then_the_verb_then_the_name(
        tool: &str,
        tense: Tense,
        drafting: bool,
        expected: &str,
    ) {
        assert_eq!(super::label(tool, tense, drafting), expected);
    }
}
