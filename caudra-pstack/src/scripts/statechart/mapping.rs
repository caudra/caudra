//! The mapping that labels a model in the reader's words: `SPEC.map.mjs`, upstream's own format.
//! It is an ES module that exports `state`, and optionally `detail`, `step`, `guard`, `timer`,
//! `cause` and `group`, and the constants `readerActions`, `regionNames`, `legend` and
//! `groupColors`. One JavaScript run serves every label of one chart: the module runs once, each
//! model's states load into it once, and each label is one request that the run answers.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value as Json, json};
use thiserror::Error;
use workcell_js_runtime::{
    CallId, Image, Limits, Progress, Run, RunOptions, Runtime, SourceKind, State, Stop,
    Termination, script_position,
};
use workcell_syntax_runtime::{
    Grammar, Node, ParseOptions, SyntaxError, SyntaxRuntime, SyntaxTree,
};

use super::model::Vars;

const PRELUDE: &str = include_str!("mapping.js");
/// The host call through which the run asks for its next request, with its answer to the last.
const NEXT: &str = "next";
pub(super) const POLLS_PER_REQUEST: u64 = 1_000;
pub(super) const WALL_TIME_PER_REQUEST: Duration = Duration::from_secs(10);
const MEMORY_BYTES: usize = 1 << 30;
const BYTES_PER_MIB: usize = 1 << 20;
pub(super) const RUN_OPTIONS: RunOptions = RunOptions {
    seed: 0,
    start_unix_ms: 0,
};
const STRICT: &str = "\"use strict\"; ";
const STOPPED_ANSWERING: &str = "the mapping stopped answering";
/// Bounds a parse of the untrusted mapping, far above what a mapping takes.
const PARSE_DEADLINE: Duration = Duration::from_secs(1);
/// The fields the export reader looks up by name, the only ones the syntax guest checks against
/// native tree-sitter.
const LOOKED_UP_FIELDS: &[&str] = &["alias", "declaration", "name", "source"];

const STATE: &str = "state";
const DETAIL: &str = "detail";
const STEP: &str = "step";
const CAUSE: &str = "cause";
const GROUP: &str = "group";
const LOAD: &str = "load";
const REGION_COUNT: usize = 2;

const VARIABLES: &str = r"\bVARIABLES?\s+(\w+(?:\s*,\s*\w+)*)";
const DEFINITION: &str = r"^(\w+)\s*(?:\([^)]*\))?\s*==([\s\S]*)";
const PRIMES_OR_UNCHANGED: &str = r"[\w)\]>}]'|\bUNCHANGED\b";
const BLOCK_COMMENT: &str = r"\(\*[\s\S]*?\*\)";
const LINE_COMMENT: &str = r"\\\*.*";
const TOP_LEVEL: &str = r"\n(\S)";
const MAPPING_WORDS: ModuleWords = ModuleWords {
    import: "a mapping cannot import; write what it needs in the mapping itself",
    default: "export each label by its name, such as `export function state(v, facts)`, not as default",
    from: "a mapping cannot re-export from another module",
};

static IMAGE: LazyLock<Result<Image, String>> = LazyLock::new(|| image(PRELUDE));

/// The JavaScript image a module runs on, with `prelude` serving its requests.
pub(super) fn image(prelude: &str) -> Result<Image, String> {
    let limits = Limits {
        polls: POLLS_PER_REQUEST,
        wall_time: WALL_TIME_PER_REQUEST,
        memory_bytes: MEMORY_BYTES,
        host_calls: u32::MAX,
        ..Limits::default()
    };
    smol::block_on(Runtime::shared())
        .and_then(|runtime| Image::prepare(&runtime, prelude, limits))
        .map_err(|error| error.to_string())
}

#[derive(Debug, Error)]
pub enum MappingError {
    #[error("cannot read {}: {source}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{name}: {message}")]
    Syntax { name: String, message: String },
    /// The sandboxed parser trapped, ran past its deadline, refused the module or returned output
    /// that failed validation, so the module never runs.
    #[error("{name}: the JavaScript parser failed: {source}")]
    Parser { name: String, source: SyntaxError },
    #[error("{name}: line {line}: {message}")]
    Module {
        name: String,
        line: usize,
        message: &'static str,
    },
    #[error("{name}: the mapping must export `state(v, facts)`")]
    NoState { name: String },
    #[error("{name}: {message}")]
    Constant { name: String, message: String },
    #[error("{name}: the module failed: {message}")]
    Load { name: String, message: String },
    #[error("{name}: {function}() failed: {message}")]
    Call {
        name: String,
        function: String,
        message: String,
    },
    #[error("{name}: {function}() must return {expected}; got {got}")]
    Returned {
        name: String,
        function: String,
        expected: String,
        got: String,
    },
    #[error("{name}: {message}")]
    Lacks { name: String, message: String },
    #[error("{name}: the JavaScript runtime failed: {message}")]
    Runtime { name: String, message: String },
}

/// The legend's words for each status, where the mapping gives them.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
pub struct Legend {
    pub works: Option<String>,
    pub wrong: Option<String>,
    pub fixed: Option<String>,
}

/// One model state's labels: the reader's, the developer's when the mapping has `detail`, and its
/// group, empty for none, when the mapping has `group`.
#[derive(Debug, Deserialize)]
pub struct StateWords {
    pub state: String,
    pub detail: Option<String>,
    pub group: Option<String>,
}

/// One step's words: what the reader sees, the seconds a timer step waits, and when it can
/// happen, without brackets.
#[derive(Debug, Clone, Deserialize)]
pub struct StepWords {
    #[serde(rename = "step")]
    pub said: String,
    #[serde(rename = "timer")]
    pub seconds: Option<f64>,
    pub guard: String,
}

/// A model whose states the run holds, by their index in the model.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Loaded {
    model: u32,
}

/// What the module exports, as the run first reports it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Exports {
    refused: Option<String>,
    #[serde(default)]
    functions: BTreeSet<String>,
    #[serde(default)]
    reader_actions: BTreeSet<String>,
    region_names: Option<[String; REGION_COUNT]>,
    #[serde(default)]
    legend: Legend,
    #[serde(default)]
    group_colors: Vec<(String, Option<String>)>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Answer<T> {
    Lacks { lacks: String },
    Returned { returned: ReturnedValue },
    Failed { failed: Failure },
    Answered(T),
}

#[derive(Deserialize)]
struct ReturnedValue {
    function: String,
    expected: String,
    got: String,
}

#[derive(Deserialize)]
struct Failure {
    function: String,
    message: String,
    stack: String,
}

#[derive(Deserialize)]
struct Cause {
    cause: Option<String>,
}

/// The run that serves a mapping's labels, and the host call it waits on for the next request,
/// or why it ended.
struct Server {
    run: Run,
    waiting: Result<CallId, String>,
}

pub struct Mapping {
    name: String,
    server: Mutex<Server>,
    functions: BTreeSet<String>,
    pub reader_actions: BTreeSet<String>,
    pub region_names: Option<[String; REGION_COUNT]>,
    pub legend: Legend,
    /// Each group the mapping colours, in its order, with its colour or none for the next free one.
    pub group_colors: Vec<(String, Option<String>)>,
}

impl Mapping {
    pub fn load(path: &Path) -> Result<Self, MappingError> {
        let source = fs::read_to_string(path).map_err(|source| MappingError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&path.display().to_string(), &source)
    }

    pub fn parse(name: &str, source: &str) -> Result<Self, MappingError> {
        let runtime = |message: String| MappingError::Runtime {
            name: name.to_owned(),
            message,
        };
        let tree = parse(source).map_err(|error| MappingError::Parser {
            name: name.to_owned(),
            source: error,
        })?;
        let body = module_body(source, &tree, &MAPPING_WORDS).map_err(|(line, message)| {
            MappingError::Module {
                name: name.to_owned(),
                line,
                message,
            }
        })?;
        let image = IMAGE.as_ref().map_err(|message| runtime(message.clone()))?;
        image
            .check_syntax(source, SourceKind::Module)
            .map_err(|error| match error {
                workcell_js_runtime::Error::Syntax(syntax) => MappingError::Syntax {
                    name: name.to_owned(),
                    message: syntax.to_string(),
                },
                other => runtime(other.to_string()),
            })?;
        let mut run = image
            .instantiate(RUN_OPTIONS, |function: &str, _: &str| {
                Err(Stop {
                    reason: format!("the mapping has no host function {function}"),
                })
            })
            .map_err(|error| runtime(error.to_string()))?;
        let progress = run
            .start(&body)
            .map_err(|error| runtime(error.to_string()))?;
        let (waiting, exports) = next(progress).map_err(|message| MappingError::Load {
            name: name.to_owned(),
            message,
        })?;
        let exports: Exports =
            serde_json::from_str(&exports).map_err(|error| runtime(error.to_string()))?;
        if let Some(message) = exports.refused {
            return Err(MappingError::Constant {
                name: name.to_owned(),
                message,
            });
        }
        if !exports.functions.contains(STATE) {
            return Err(MappingError::NoState {
                name: name.to_owned(),
            });
        }
        Ok(Self {
            name: name.to_owned(),
            server: Mutex::new(Server {
                run,
                waiting: Ok(waiting),
            }),
            functions: exports.functions,
            reader_actions: exports.reader_actions,
            region_names: exports.region_names,
            legend: exports.legend,
            group_colors: exports.group_colors,
        })
    }

    pub fn has_detail(&self) -> bool {
        self.functions.contains(DETAIL)
    }

    pub fn has_group(&self) -> bool {
        self.functions.contains(GROUP)
    }

    /// Whether only the reader's own actions are among `enabled`, so nothing happens until the
    /// reader acts.
    pub fn settled<'a>(&self, mut enabled: impl Iterator<Item = &'a str>) -> bool {
        enabled.all(|action| self.reader_actions.contains(action))
    }

    /// Hands the run one model's states, each with the actions it enables. A second model's states
    /// fail when the mapping reads one of the `lacks` paths, which the model `label` does not have.
    pub fn load_model(
        &self,
        states: &[Vars],
        enabled: &[Vec<&str>],
        lacking: Option<(&[Vec<String>], &str)>,
    ) -> Result<Loaded, MappingError> {
        let settled: Vec<bool> = enabled
            .iter()
            .map(|actions| self.settled(actions.iter().copied()))
            .collect();
        let (lacks, label) = lacking.unzip();
        let request = json!({ LOAD: {
            "states": states,
            "enabled": enabled,
            "settled": settled,
            "lacks": lacks,
            "label": label,
        }});
        let polls = POLLS_PER_REQUEST.saturating_add(states.len() as u64);
        self.ask(LOAD, &request, polls)
    }

    /// The labels of state `index` of a loaded model.
    pub fn state(&self, model: Loaded, index: usize) -> Result<StateWords, MappingError> {
        self.ask(
            STATE,
            &json!({ STATE: [model.model, index] }),
            POLLS_PER_REQUEST,
        )
    }

    /// The words of the step `action` from state `from` to state `to` of a loaded model. Without
    /// `step` they are the action itself; empty words draw no label.
    pub fn step(
        &self,
        model: Loaded,
        action: &str,
        from: usize,
        to: usize,
    ) -> Result<StepWords, MappingError> {
        let request = json!({ STEP: [model.model, action, from, to] });
        self.ask(STEP, &request, POLLS_PER_REQUEST)
    }

    /// The hidden reason state `index` breaks `rule`, or `None` when the end state stands in for it.
    pub fn cause(
        &self,
        model: Loaded,
        index: usize,
        rule: &str,
    ) -> Result<Option<String>, MappingError> {
        let request = json!({ CAUSE: [model.model, index, rule] });
        let cause: Cause = self.ask(CAUSE, &request, POLLS_PER_REQUEST)?;
        Ok(cause.cause)
    }

    fn ask<T: DeserializeOwned>(
        &self,
        function: &str,
        request: &Json,
        polls: u64,
    ) -> Result<T, MappingError> {
        let call = |message: String| MappingError::Call {
            name: self.name.clone(),
            function: function.to_owned(),
            message,
        };
        let mut server = lock(&self.server);
        let waiting = server.waiting.clone().map_err(call)?;
        server.run.reset_budget(polls, WALL_TIME_PER_REQUEST);
        let answered = server
            .run
            .settle(waiting, Ok(&request.to_string()))
            .map_err(|error| error.to_string())
            .and_then(next);
        let answer = match answered {
            Ok((waiting, answer)) => {
                server.waiting = Ok(waiting);
                answer
            }
            Err(message) => {
                server.waiting = Err(message.clone());
                return Err(call(message));
            }
        };
        drop(server);
        let answer: Answer<T> =
            serde_json::from_str(&answer).map_err(|error| MappingError::Runtime {
                name: self.name.clone(),
                message: error.to_string(),
            })?;
        match answer {
            Answer::Answered(value) => Ok(value),
            Answer::Lacks { lacks } => Err(MappingError::Lacks {
                name: self.name.clone(),
                message: lacks,
            }),
            Answer::Returned { returned } => Err(MappingError::Returned {
                name: self.name.clone(),
                function: returned.function,
                expected: returned.expected,
                got: returned.got,
            }),
            Answer::Failed { failed } => Err(MappingError::Call {
                name: self.name.clone(),
                function: failed.function,
                message: located(&failed.message, &failed.stack),
            }),
        }
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The run's next `next` call and the answer it carries, or why the run ended instead.
pub(super) fn next(progress: Progress) -> Result<(CallId, String), String> {
    match progress.state {
        State::Pending => progress
            .calls
            .into_iter()
            .find(|call| call.name == NEXT)
            .map(|call| (call.id, call.args))
            .ok_or_else(|| STOPPED_ANSWERING.to_owned()),
        State::Rejected(thrown) => {
            let (message, stack) = thrown.split_once('\n').unwrap_or((&thrown, ""));
            Err(located(message, stack))
        }
        State::Fulfilled(_) => Err(STOPPED_ANSWERING.to_owned()),
        State::Terminated(termination) => Err(stopped(&termination)),
    }
}

fn stopped(termination: &Termination) -> String {
    match termination {
        Termination::PollBudget | Termination::WallTime => {
            "it ran too long and was stopped; look for a loop that never ends".to_owned()
        }
        Termination::MemoryCap => format!(
            "it used more than {} MiB of memory and was stopped",
            MEMORY_BYTES / BYTES_PER_MIB
        ),
        Termination::StackOverflow => "it recursed too deeply and was stopped".to_owned(),
        other => format!("it was stopped: {other:?}"),
    }
}

/// `message`, with the line and column of the mapping where `stack` says it was thrown.
pub(super) fn located(message: &str, stack: &str) -> String {
    match script_position(stack) {
        Some((line, column)) => format!("{message} (line {line}, column {column})"),
        None => message.to_owned(),
    }
}

/// Parses the mapping in the syntax guest, which stops at [`PARSE_DEADLINE`].
pub(super) fn parse(source: &str) -> Result<SyntaxTree, SyntaxError> {
    let runtime = SyntaxRuntime::shared()?;
    let options = ParseOptions {
        deadline: Some(Instant::now() + PARSE_DEADLINE),
        fields: Some(LOOKED_UP_FIELDS),
        ..ParseOptions::default()
    };
    runtime.parse(Grammar::JavaScript, source.as_bytes(), &options)
}

/// How a module's refusals word what it cannot do.
#[derive(Clone, Copy)]
pub(super) struct ModuleWords {
    pub(super) import: &'static str,
    pub(super) default: &'static str,
    pub(super) from: &'static str,
}

/// The module as the body the run executes: strict, its `export` keywords blanked so every
/// line and column stays where it was, and a last line that serves its exports. Imports, default
/// exports and re-exports are refused with the 1-based line they are on. A module that does not
/// parse comes back as it is, for the syntax check to say where.
pub(super) fn module_body(
    source: &str,
    tree: &SyntaxTree,
    words: &ModuleWords,
) -> Result<String, (usize, &'static str)> {
    let ModuleWords {
        import,
        default,
        from,
    } = *words;
    const PATTERN: &str = "export each name on its own, not through a destructuring pattern";
    let root = tree.root_node();
    if root.has_error() {
        return Ok(source.to_owned());
    }
    let mut blanks = Vec::new();
    let mut exports: Vec<(String, String)> = Vec::new();
    let text = |node: Node| source[node.byte_range()].to_owned();
    let mut cursor = root.walk();
    for statement in root.named_children(&mut cursor) {
        let line = statement.start_position().row + 1;
        match statement.kind() {
            "import_statement" => return Err((line, import)),
            "export_statement" => {}
            _ => continue,
        }
        let mut children = statement.walk();
        let tokens: Vec<Node> = statement.children(&mut children).collect();
        if tokens.iter().any(|token| token.kind() == "default") {
            return Err((line, default));
        }
        if statement.child_by_field_name("source").is_some() {
            return Err((line, from));
        }
        if let Some(declaration) = statement.child_by_field_name("declaration") {
            blanks.push(tokens[0].byte_range());
            match declaration.child_by_field_name("name") {
                Some(name) => exports.push((text(name), text(name))),
                None => {
                    let mut declarators = declaration.walk();
                    for declarator in declaration.named_children(&mut declarators) {
                        let Some(name) = declarator.child_by_field_name("name") else {
                            continue;
                        };
                        if name.kind() != "identifier" {
                            return Err((line, PATTERN));
                        }
                        exports.push((text(name), text(name)));
                    }
                }
            }
            continue;
        }
        blanks.push(statement.byte_range());
        for clause in tokens
            .iter()
            .filter(|token| token.kind() == "export_clause")
        {
            let mut specifiers = clause.walk();
            for specifier in clause.named_children(&mut specifiers) {
                let Some(local) = specifier.child_by_field_name("name") else {
                    continue;
                };
                let exported = specifier.child_by_field_name("alias").unwrap_or(local);
                if local.kind() != "identifier" {
                    return Err((line, PATTERN));
                }
                exports.push((
                    text(exported).trim_matches(['"', '\'']).to_owned(),
                    text(local),
                ));
            }
        }
    }
    let mut body = source.to_owned();
    for range in blanks {
        let blank: String = source[range.clone()]
            .chars()
            .map(|c| if c == '\n' { c } else { ' ' })
            .collect();
        body.replace_range(range, &blank);
    }
    let served: Vec<String> = exports
        .iter()
        .map(|(exported, local)| format!("{}: {local}", Json::from(exported.as_str())))
        .collect();
    Ok(format!(
        "{STRICT}{body}\nreturn await __serve({{ {} }});",
        served.join(", ")
    ))
}

/// A mapping to start from, for a spec that has none: every label reads as the raw values, and
/// every step as its action, until someone writes the reader's words.
pub fn scaffold(name: &str, spec: &str) -> String {
    let text = without_comments(spec);
    let variables: Vec<&str> = Regex::new(VARIABLES)
        .expect("valid regex")
        .captures_iter(&text)
        .flat_map(|found| found.get(1).map_or("", |list| list.as_str()).split(','))
        .map(str::trim)
        .collect();
    let actions = actions(&text);
    let steps: String = actions
        .iter()
        .map(|action| format!("\t{}: {},\n", Json::from(*action), Json::from(*action)))
        .collect();
    format!(
        r##"// Chart labels for {name}, for pstack.statechart. Write labels in plain words, not variable or action names.
// A JavaScript module, run in a sandbox: it cannot import, and the chart reads what it exports.
// v, before, and after map each variable to its value. Strings, numbers, and booleans keep their kind.
// Sequences, tuples, and sets become arrays, indexed from 0. Records and functions become objects.
// Variables: {variables}.

// The actions the reader takes. facts.settled is true when only these are enabled, and the overview
// keeps the shortest path to each settled state, plus every bug path.
export const readerActions = [];

// The label for one model state. facts.enabled is the set of actions the state enables,
// including steps that change no variable. Write it as "context: progress", such as
// "Offline: upload queued": the chart puts the states of one context in one box.
// Do not claim a result that a pending step can still change, such as "upload failed" while a
// retry is still queued.
export function state(v, facts) {{
	return JSON.stringify(v);
}}

// The names of the two parallel regions, when the overview draws them: contexts, then progress.
// export const regionNames = ["Network", "What happened to the file"];

// The group of one model state, in words the reader sees, such as "Upload done". The chart fills
// the states of one group with one color, and the legend names the groups. The model checker still
// decides which states break a rule, and draws them with a thick red border on top of the group color.
// groupColors gives a group a light color. Groups without one take a palette color.
// export function group(v, facts) {{}}
// export const groupColors = {{ "Upload done": "#d1f2eb" }};

// The label for one step. A step that leaves the reader in the same state is not drawn,
// unless the reader takes it on a bug path. "" draws no label, and a numbered bug step shows the action.
const STEPS = {{
{steps}}};
export function step(action, before, after) {{
	return STEPS[action] ?? action;
}}

// When the step can happen, in plain words, such as "offline or disk full". The chart shows
// "step [words]". "" adds nothing.
// export function guard(action, before, after) {{}}

// For a timer step, how many seconds the code waits, from the constant in the code. The chart
// shows "after N s, step". Return nothing for other steps.
// export function timer(action, before, after) {{}}

// Why a bad state is bad, in words a product manager reads, such as "the laptop went offline, and
// the app drops an upload it cannot send". No variable, function, or event names.
// Counterexamples that break one rule with one cause are one bug, so two bugs that end on the
// same screen stay apart only if their causes differ. Return null to group by the end state.
// export function cause(v, facts, invariant) {{}}

// The developer's words for one model state. With it, each bug is also drawn through these states.
// export function detail(v, facts) {{}}

// The legend's words for each status, in place of the defaults. Group entries keep their names.
// export const legend = {{ works: "Works on main", wrong: "Wrong on main", fixed: "Fixed in the open PR" }};
"##,
        variables = variables.join(", "),
    )
}

fn without_comments(spec: &str) -> String {
    let blocks = Regex::new(BLOCK_COMMENT).expect("valid regex");
    let lines = Regex::new(LINE_COMMENT).expect("valid regex");
    lines
        .replace_all(&blocks.replace_all(spec, " "), " ")
        .into_owned()
}

/// Every definition that primes a variable or leaves some unchanged, sorted: the actions. A
/// definition only another action calls is listed too, though no step is named after it.
fn actions(text: &str) -> Vec<&str> {
    let definition = Regex::new(DEFINITION).expect("valid regex");
    let changes = Regex::new(PRIMES_OR_UNCHANGED).expect("valid regex");
    let starts = Regex::new(TOP_LEVEL).expect("valid regex");
    let mut bounds: Vec<usize> = starts
        .captures_iter(text)
        .filter_map(|c| c.get(1))
        .map(|m| m.start())
        .collect();
    bounds.insert(0, 0);
    bounds.push(text.len());
    let found: BTreeSet<&str> = bounds
        .windows(2)
        .filter_map(|pair| definition.captures(&text[pair[0]..pair[1]]))
        .filter(|captures| changes.is_match(&captures[2]))
        .filter_map(|captures| captures.get(1).map(|name| name.as_str()))
        .collect();
    found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::scripts::statechart::model::explore;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/statechart");
    const NAME: &str = "Test.map.mjs";
    const MUST_PARSE: &str = "the mapping must parse";
    const MUST_CALL: &str = "the mapping must run";
    const MUST_LOAD: &str = "the states must load";
    const MUST_EXPLORE: &str = "the model must explore";
    const STATE_S: &str = "export const state = () => \"s\";\n";
    const SECOND_LABEL: &str = "the fix";
    const RAN_TOO_LONG: &str = "ran too long";

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(FIXTURES).join(name)
    }

    fn mapping(source: &str) -> Mapping {
        Mapping::parse(NAME, source).expect(MUST_PARSE)
    }

    fn vars(json: Json) -> Vars {
        let Json::Object(vars) = json else {
            panic!("vars are an object");
        };
        vars
    }

    /// One state with `vars`, which enables nothing.
    fn one(mapping: &Mapping, json: Json) -> Loaded {
        mapping
            .load_model(&[vars(json)], &[Vec::new()], None)
            .expect(MUST_LOAD)
    }

    fn label(source: &str, json: Json) -> Result<String, MappingError> {
        let mapping = mapping(source);
        let model = one(&mapping, json);
        mapping.state(model, 0).map(|words| words.state)
    }

    #[test]
    fn output_folder_labels_its_first_state_as_upstream() {
        let model = explore(&fixture("OutputFolder.tla"), &fixture("OutputFolder.cfg"))
            .expect(MUST_EXPLORE);
        let mapping = Mapping::load(&fixture("OutputFolder.map.mjs")).expect(MUST_PARSE);
        let enabled = vec![vec!["Start"]; model.states.len()];
        let loaded = mapping
            .load_model(&model.states, &enabled, None)
            .expect(MUST_LOAD);
        let first = model.initial[0];
        let words = mapping.state(loaded, first).expect(MUST_CALL);
        assert_eq!(words.state, "Before any run: no folder");
        assert_eq!(words.group.as_deref(), Some("Not started"));
        assert_eq!(words.detail, None);
        assert_eq!(
            mapping
                .cause(loaded, first, "KeepsYourFiles")
                .expect(MUST_CALL)
                .as_deref(),
            Some("a run deleted a folder that had your notes in it")
        );
        assert_eq!(
            mapping.cause(loaded, first, "Unlisted").expect(MUST_CALL),
            None
        );
    }

    #[test]
    fn output_folder_says_every_step_upstream_says() {
        let model = explore(&fixture("OutputFolder.tla"), &fixture("OutputFolder.cfg"))
            .expect(MUST_EXPLORE);
        let mapping = Mapping::load(&fixture("OutputFolder.map.mjs")).expect(MUST_PARSE);
        let enabled = vec![Vec::new(); model.states.len()];
        let loaded = mapping
            .load_model(&model.states, &enabled, None)
            .expect(MUST_LOAD);
        let said: BTreeSet<String> = model
            .steps
            .iter()
            .map(|step| {
                let action = step.action.as_deref().expect("every step is named");
                mapping
                    .step(loaded, action, step.from, step.to)
                    .expect(MUST_CALL)
                    .said
            })
            .collect();
        for words in [
            "you start run 1",
            "you start run 2 in a second shell",
            "run 1 says the input is wrong",
            "run 2 moves its folder into place",
            "you kill run 1's Node, and its TLC keeps running",
            "",
        ] {
            assert!(said.contains(words), "{words:?} not among {said:?}");
        }
        assert!(
            said.iter().all(|words| !words.contains("undefined")),
            "{said:?}"
        );
    }

    #[test]
    fn constants_read_as_upstream_exports() {
        let mapping = mapping(&format!(
            r##"{STATE_S}
            export const readerActions = ["Start", "Edit"];
            export const regionNames = ["Network", "Progress"];
            export const legend = {{ works: "Works on main" }};
            export const groupColors = {{ Done: "#d1f2eb", Busy: null, Idle: "" }};
            "##
        ));
        assert_eq!(
            mapping.reader_actions,
            BTreeSet::from(["Edit".to_owned(), "Start".to_owned()])
        );
        assert_eq!(
            mapping.region_names,
            Some(["Network".to_owned(), "Progress".to_owned()])
        );
        assert_eq!(
            mapping.legend,
            Legend {
                works: Some("Works on main".to_owned()),
                ..Legend::default()
            }
        );
        assert_eq!(
            mapping.group_colors,
            vec![
                ("Done".to_owned(), Some("#d1f2eb".to_owned())),
                ("Busy".to_owned(), None),
                ("Idle".to_owned(), None),
            ]
        );
        assert!(mapping.settled(["Start", "Edit"].into_iter()));
        assert!(!mapping.settled(["Start", "Tick"].into_iter()));
    }

    #[test]
    fn missing_functions_fall_back_as_upstream() {
        let mapping = mapping(
            "export function state(v, facts) { return `${facts.settled} ${[...facts.enabled]}`; }",
        );
        let model = one(&mapping, json!({}));
        let words = mapping.step(model, "Pay", 0, 0).expect(MUST_CALL);
        assert_eq!(
            (words.said.as_str(), words.seconds, words.guard.as_str()),
            ("Pay", None, "")
        );
        assert_eq!(mapping.cause(model, 0, "Rule").expect(MUST_CALL), None);
        let state = mapping.state(model, 0).expect(MUST_CALL);
        assert_eq!(
            (state.state.as_str(), state.detail, state.group),
            ("true ", None, None)
        );
    }

    #[test]
    fn facts_hold_the_enabled_set_and_whether_the_state_is_settled() {
        let mapping = mapping(
            r#"export const readerActions = ["Pay"];
            export const state = (v, facts) => `${facts.enabled.has("Pay")} ${facts.enabled.size} ${facts.settled}`;"#,
        );
        let model = mapping
            .load_model(
                &[vars(json!({})), vars(json!({}))],
                &[vec!["Pay"], vec!["Pay", "Tick"]],
                None,
            )
            .expect(MUST_LOAD);
        let labels: Vec<String> = (0..2)
            .map(|index| mapping.state(model, index).expect(MUST_CALL).state)
            .collect();
        assert_eq!(labels, ["true 1 true", "true 2 false"]);
    }

    #[test_case("() => \" [offline] \"" => "offline"; "brackets and space go")]
    #[test_case("() => undefined" => ""; "nothing is no words")]
    #[test_case("() => 3" => "3"; "a number reads as text")]
    fn guard_words(guard: &str) -> String {
        let mapping = mapping(&format!("{STATE_S}export const guard = {guard};"));
        let model = one(&mapping, json!({}));
        mapping.step(model, "Retry", 0, 0).expect(MUST_CALL).guard
    }

    #[test_case("5" => Some(5.0); "whole seconds")]
    #[test_case("1.5" => Some(1.5); "fractions")]
    #[test_case("undefined" => None; "nothing")]
    #[test_case("null" => None; "null")]
    #[test_case("\"\"" => None; "empty text")]
    fn timer_seconds(returned: &str) -> Option<f64> {
        let mapping = mapping(&format!("{STATE_S}export const timer = () => {returned};"));
        let model = one(&mapping, json!({}));
        mapping.step(model, "Retry", 0, 0).expect(MUST_CALL).seconds
    }

    #[test_case("0" => "0"; "zero")]
    #[test_case("-1.5" => "-1.5"; "negative")]
    #[test_case("\"soon\"" => "\"soon\""; "words")]
    fn timer_refuses_what_is_not_a_wait(returned: &str) -> String {
        let mapping = mapping(&format!("{STATE_S}export const timer = () => {returned};"));
        let model = one(&mapping, json!({}));
        let error = mapping.step(model, "Retry", 0, 0).expect_err("refused");
        let MappingError::Returned { function, got, .. } = error else {
            panic!("refused for what it returned: {error}");
        };
        assert_eq!(function, "timer");
        got
    }

    #[test_case("" => matches MappingError::NoState { .. }; "no state")]
    #[test_case("export const state = \"s\";" => matches MappingError::NoState { .. }; "a state that is not a function")]
    #[test_case("export function state(v) { return \"s\"" => matches MappingError::Syntax { .. }; "parse error")]
    #[test_case("import fs from \"fs\";\nexport const state = () => \"s\";" => matches MappingError::Module { line: 1, .. }; "an import")]
    #[test_case("\nexport default function state() { return \"s\"; }" => matches MappingError::Module { line: 2, .. }; "a default export")]
    #[test_case("export const { state } = { state: () => \"s\" };" => matches MappingError::Module { .. }; "a destructured export")]
    #[test_case("export * from \"./other.mjs\";" => matches MappingError::Module { .. }; "a re-export")]
    #[test_case("throw new Error(\"boom\");" => matches MappingError::Load { .. }; "a module that throws")]
    #[test_case("for (;;) {}" => matches MappingError::Load { message, .. } if message.contains(RAN_TOO_LONG); "a module that never ends")]
    #[test_case("export const state = () => \"s\";\nexport const legend = { broken: \"x\" };" => matches MappingError::Constant { .. }; "unknown legend key")]
    #[test_case("export const state = () => \"s\";\nexport const regionNames = [\"one\"];" => matches MappingError::Constant { .. }; "one region name")]
    #[test_case("export const state = () => \"s\";\nexport const readerActions = [1];" => matches MappingError::Constant { .. }; "action that is not a name")]
    #[test_case("export const state = () => \"s\";\nexport const groupColors = [[\"Done\", \"#fff\"]];" => matches MappingError::Constant { .. }; "colors as pairs")]
    fn refused_mapping(source: &str) -> MappingError {
        Mapping::parse(NAME, source).err().expect("refused")
    }

    /// A parser that dies on a mapping must refuse it, again when the runtime refuses the source it
    /// remembers trapping, while the next mapping parses on a fresh instance.
    #[cfg(debug_assertions)]
    #[test]
    fn a_mapping_that_traps_the_parser_is_refused_and_the_next_one_still_parses() {
        use workcell_syntax_runtime::TrapKind;
        use workcell_syntax_runtime::fault::{Fault, inject};

        const TRAPPING_MARKER: &str = "mapping-trap-marker";
        inject(TRAPPING_MARKER, Fault::Every);
        let trapping = format!("{STATE_S}// {TRAPPING_MARKER}\n");
        let kind = TrapKind::Other;
        for expected in [
            SyntaxError::Trapped { kind },
            SyntaxError::Remembered { kind },
        ] {
            let error = Mapping::parse(NAME, &trapping).err().expect("refused");
            assert!(
                matches!(&error, MappingError::Parser { source, .. } if *source == expected),
                "{error}"
            );
        }
        assert_eq!(label(STATE_S, json!({})).expect(MUST_CALL), "s");
    }

    #[test]
    fn a_refused_constant_says_what_it_got() {
        let error = Mapping::parse(NAME, &format!("{STATE_S}export const readerActions = [1];"))
            .err()
            .expect("refused");
        assert_eq!(
            error.to_string(),
            "Test.map.mjs: readerActions must be an array of action names; got [1]"
        );
    }

    #[test_case("v.count" => "1"; "a number")]
    #[test_case("v.missing" => "nothing"; "a variable the state lacks")]
    fn state_must_be_text(body: &str) -> String {
        let error = label(
            &format!("export const state = (v) => {body};"),
            json!({"count": 1}),
        )
        .expect_err("refused");
        let MappingError::Returned { function, got, .. } = error else {
            panic!("refused for what it returned: {error}");
        };
        assert_eq!(function, STATE);
        got
    }

    #[test_case("export function state(v) {\n\treturn v.a.b;\n}" => "Test.map.mjs: state() failed: TypeError: cannot read property 'b' of undefined (line 2, column 9)"; "a type error")]
    #[test_case("export function state(v) {\n\tundeclared = 1;\n}" => "Test.map.mjs: state() failed: ReferenceError: undeclared is not defined (line 2, column 2)"; "the module is strict")]
    #[test_case("export function state() {\n\tthrow \"plain\";\n}" => "Test.map.mjs: state() failed: \"plain\""; "a thrown value")]
    fn a_failed_call_says_where(source: &str) -> String {
        label(source, json!({})).expect_err("failed").to_string()
    }

    #[test]
    fn a_failed_detail_names_detail() {
        let mapping = mapping(&format!("{STATE_S}export const detail = (v) => v.a.b;"));
        let model = one(&mapping, json!({}));
        let error = mapping.state(model, 0).expect_err("failed");
        assert!(
            matches!(&error, MappingError::Call { function, .. } if function == DETAIL),
            "{error}"
        );
    }

    #[test_case("Object.keys(v).sort().join(\" \")" => "note retries"; "keys")]
    #[test_case("Object.keys(v.note).join(\" \")" => "text"; "nested keys")]
    #[test_case("`${\"rev\" in v.note} ${\"count\" in v}`" => "false false"; "in")]
    #[test_case("JSON.stringify(v)" => r#"{"note":{"text":"hi"},"retries":0}"#; "json")]
    #[test_case("String(v.other)" => "undefined"; "a field neither model has")]
    #[test_case("(() => { try { return String(v.count); } catch { return \"caught\"; } })()" => "caught"; "a caught read")]
    fn a_second_models_state_reads_what_it_has(body: &str) -> String {
        second_label(body).expect(MUST_CALL)
    }

    #[test_case("v.count" => "count"; "a variable")]
    #[test_case("v.note.rev" => "note.rev"; "a nested field")]
    #[test_case("v.count[0]" => "count"; "an index into it")]
    #[test_case("v.count.toString()" => "count"; "a method of it")]
    #[test_case("[v.note].map((note) => note.rev).join()" => "note.rev"; "through a callback")]
    fn a_second_models_state_refuses_what_it_lacks(body: &str) -> String {
        let error = second_label(body).expect_err("refused");
        let MappingError::Lacks { message, .. } = &error else {
            panic!("refused as lacking: {error}");
        };
        let (field, at) = message
            .strip_prefix(&format!("{SECOND_LABEL} has no "))
            .and_then(|rest| rest.split_once(", and the mapping reads "))
            .expect("upstream's message");
        assert!(
            at.starts_with(&format!("v.{field} on its states.")),
            "{message}"
        );
        field.to_owned()
    }

    #[test]
    fn a_lacked_read_says_what_upstream_says() {
        let error = second_label("v.note.rev").expect_err("refused");
        assert_eq!(
            error.to_string(),
            "Test.map.mjs: the fix has no note.rev, and the mapping reads v.note.rev on its states. Label states and steps only from what both models have, or test \"rev\" in v.note first."
        );
    }

    fn second_label(body: &str) -> Result<String, MappingError> {
        let mapping = mapping(&format!("export const state = (v) => {body};"));
        let lacks = [
            vec!["note".to_owned(), "rev".to_owned()],
            vec!["count".to_owned()],
        ];
        let model = mapping
            .load_model(
                &[vars(json!({"note": {"text": "hi"}, "retries": 0}))],
                &[Vec::new()],
                Some((&lacks, SECOND_LABEL)),
            )
            .expect(MUST_LOAD);
        mapping.state(model, 0).map(|words| words.state)
    }

    #[test]
    fn one_run_serves_every_label() {
        let mapping = mapping(
            "let calls = 0;\nexport function state() { calls += 1; return String(calls); }",
        );
        let model = mapping
            .load_model(
                &[vars(json!({})), vars(json!({}))],
                &[Vec::new(), Vec::new()],
                None,
            )
            .expect(MUST_LOAD);
        let labels: Vec<String> = [0, 1, 0]
            .into_iter()
            .map(|index| mapping.state(model, index).expect(MUST_CALL).state)
            .collect();
        assert_eq!(labels, ["1", "2", "3"]);
    }

    #[test]
    fn named_export_clauses_are_read() {
        let source = "function label() { return \"s\"; }\nfunction words(a) { return a.toLowerCase(); }\nexport { label as state, words as \"step\" };";
        let mapping = mapping(source);
        let model = one(&mapping, json!({}));
        assert_eq!(mapping.state(model, 0).expect(MUST_CALL).state, "s");
        assert_eq!(
            mapping.step(model, "Pay", 0, 0).expect(MUST_CALL).said,
            "pay"
        );
    }

    #[test]
    fn labels_are_deterministic() {
        let source = "export const state = () => `${Math.random()} ${Date.now()}`;";
        let first = label(source, json!({})).expect(MUST_CALL);
        assert_eq!(label(source, json!({})).expect(MUST_CALL), first);
    }

    #[test]
    fn a_runaway_label_stops_and_the_mapping_stays_stopped() {
        let mapping = mapping("export function state() { for (;;) {} }");
        let model = one(&mapping, json!({}));
        for _ in 0..2 {
            let error = mapping.state(model, 0).expect_err("stopped");
            assert!(
                matches!(&error, MappingError::Call { function, message, .. } if function == STATE && message.contains(RAN_TOO_LONG)),
                "{error}"
            );
        }
    }

    #[test]
    fn scaffold_lists_variables_and_actions_and_runs() {
        let spec = fs::read_to_string(fixture("OutputFolder.tla")).expect("fixture");
        let source = scaffold("OutputFolder", &spec);
        assert!(source.contains(
            "// Variables: pc, inputOk, snap, read, out, aside, spec, noted, wrote, broke, exitCode."
        ));
        assert!(source.contains("\t\"Start\": \"Start\",\n"), "{source}");
        let mapping = mapping(&source);
        let model = explore(&fixture("OutputFolder.tla"), &fixture("OutputFolder.cfg"))
            .expect(MUST_EXPLORE);
        let enabled = vec![Vec::new(); model.states.len()];
        let loaded = mapping
            .load_model(&model.states, &enabled, None)
            .expect(MUST_LOAD);
        let first = model.initial[0];
        let label = mapping.state(loaded, first).expect(MUST_CALL).state;
        assert!(
            label.starts_with('{') && label.contains("\"pc\""),
            "{label}"
        );
        for action in ["Start", "Unknown"] {
            assert_eq!(
                mapping
                    .step(loaded, action, first, first)
                    .expect(MUST_CALL)
                    .said,
                action
            );
        }
    }
}
