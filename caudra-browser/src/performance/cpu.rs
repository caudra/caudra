//! A V8 CPU profile, as `Profiler.stop` answers and a `.cpuprofile` file holds, read bottom up:
//! how long each function ran itself and with what it called, weighted by the time between
//! samples rather than their count.

use std::collections::{HashMap, HashSet};
use std::mem;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::network::StackFrame;
use crate::origin::{Location, is_library};

/// The most functions each top list of a summary names.
pub(crate) const TOP: usize = 15;
/// The most functions a worker's or frame's [`Tree::brief`] names.
const BRIEF_TOP: usize = 5;
const ROOT: &str = "(root)";
const PROGRAM: &str = "(program)";
const IDLE: &str = "(idle)";
const GARBAGE_COLLECTOR: &str = "(garbage collector)";
const ANONYMOUS: &str = "(anonymous)";
const DEFAULT_INSPECT_LIMIT: usize = 10;
const MAX_INSPECT_LIMIT: usize = 50;
const MAX_STACKS: usize = 5;
const MAX_STACK_FRAMES: usize = 12;
const MICROS_PER_TENTH_MS: f64 = 100.0;
const TENTHS: f64 = 10.0;
const PERCENT: f64 = 100.0;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub(crate) enum ProfileError {
    #[error("the CPU profile has no root node")]
    NoRoot,
    #[error("the CPU profile is not one Chromium writes: {0}")]
    Unreadable(String),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    nodes: Vec<ProfileNode>,
    start_time: f64,
    end_time: f64,
    #[serde(default)]
    samples: Vec<u64>,
    #[serde(default)]
    time_deltas: Vec<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileNode {
    id: u64,
    call_frame: CallFrame,
    #[serde(default)]
    children: Vec<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallFrame {
    function_name: String,
    #[serde(default)]
    script_id: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    line_number: i64,
    #[serde(default)]
    column_number: i64,
}

/// What V8 counts apart from the page's functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Special {
    Root,
    Program,
    Idle,
    GarbageCollector,
}

impl Special {
    fn of(frame: &CallFrame) -> Option<Self> {
        if !frame.url.is_empty() {
            return None;
        }
        match frame.function_name.as_str() {
            ROOT => Some(Self::Root),
            PROGRAM => Some(Self::Program),
            IDLE => Some(Self::Idle),
            GARBAGE_COLLECTOR => Some(Self::GarbageCollector),
            _ => None,
        }
    }
}

/// One function of the page: every node of the profile at the same place in the same script.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Function {
    pub name: String,
    pub url: String,
    pub script: String,
    /// Where it starts in its script's resource, from 0.
    pub line: u32,
    pub column: u32,
    special: Option<Special>,
    self_us: f64,
    /// Its time with what it called, each sample counted once however deep it recursed.
    total_us: f64,
}

impl Function {
    /// The generated place, as a stack frame the page's source maps read.
    pub(crate) fn frame(&self) -> StackFrame {
        StackFrame {
            function: self.name.clone(),
            url: self.url.clone(),
            script: self.script.clone(),
            line: self.line,
            column: self.column,
        }
    }
}

#[derive(Debug)]
struct Node {
    function: usize,
    parent: Option<usize>,
    children: Vec<usize>,
    self_us: f64,
    /// Its own time and its descendants'.
    total_us: f64,
}

/// A profile indexed for reading: its call tree, its functions, and their times.
#[derive(Debug)]
pub(crate) struct Tree {
    nodes: Vec<Node>,
    /// Every node in an order that has each parent before its children.
    order: Vec<usize>,
    pub functions: Vec<Function>,
    duration_us: f64,
    samples: usize,
}

/// Where a function of the profile is, as the summary names it: its original file when a source
/// map covers it, else the script it ran in. Lines and columns count from 1.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Place {
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub mapped: bool,
}

impl Place {
    /// Where `frame` ran, in its script.
    pub(crate) fn generated(frame: &StackFrame) -> Self {
        let at = Location::new(&frame.url, frame.line + 1, frame.column + 1, None);
        Self {
            file: at.file,
            line: at.line,
            column: at.column,
            mapped: false,
        }
    }
}

#[derive(Debug, Serialize)]
struct Entry<'a> {
    function: &'a str,
    file: &'a str,
    line: u32,
    column: u32,
    self_ms: f64,
    total_ms: f64,
    mapped: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    library: bool,
}

#[derive(Debug, Serialize)]
struct Weighted<'a> {
    function: &'a str,
    file: &'a str,
    line: u32,
    ms: f64,
}

/// What `inspect` asks of a CPU capture: the functions named `function`, or those in files whose
/// path holds `file`, or both, with at most `limit` of them listed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CpuQuery {
    pub function: Option<String>,
    pub file: Option<String>,
    pub limit: Option<usize>,
}

impl Tree {
    pub(crate) fn of(profile: Profile) -> Result<Self, ProfileError> {
        let index: HashMap<u64, usize> = profile
            .nodes
            .iter()
            .enumerate()
            .map(|(at, node)| (node.id, at))
            .collect();
        let mut functions: Vec<Function> = Vec::new();
        let mut known: HashMap<(String, String, u32, u32), usize> = HashMap::new();
        let mut nodes = Vec::with_capacity(profile.nodes.len());
        for node in &profile.nodes {
            let frame = &node.call_frame;
            let line = u32::try_from(frame.line_number).unwrap_or_default();
            let column = u32::try_from(frame.column_number).unwrap_or_default();
            let name = match frame.function_name.as_str() {
                "" => ANONYMOUS,
                name => name,
            };
            let key = (name.to_owned(), frame.url.clone(), line, column);
            let function = *known.entry(key).or_insert_with(|| {
                functions.push(Function {
                    name: name.to_owned(),
                    url: frame.url.clone(),
                    script: frame.script_id.clone(),
                    line,
                    column,
                    special: Special::of(frame),
                    self_us: 0.0,
                    total_us: 0.0,
                });
                functions.len() - 1
            });
            nodes.push(Node {
                function,
                parent: None,
                children: node
                    .children
                    .iter()
                    .filter_map(|child| index.get(child).copied())
                    .collect(),
                self_us: 0.0,
                total_us: 0.0,
            });
        }
        for at in 0..nodes.len() {
            for child in nodes[at].children.clone() {
                nodes[child].parent.get_or_insert(at);
            }
        }
        let root = (0..nodes.len())
            .find(|at| nodes[*at].parent.is_none())
            .ok_or(ProfileError::NoRoot)?;
        let order = preorder(&nodes, root);
        let mut timestamp = profile.start_time;
        let mut stamps = Vec::with_capacity(profile.samples.len());
        for delta in &profile.time_deltas {
            timestamp += delta;
            stamps.push(timestamp);
        }
        for (at, sample) in profile.samples.iter().enumerate() {
            let Some(&node) = index.get(sample) else {
                continue;
            };
            let (Some(start), end) = (stamps.get(at), stamps.get(at + 1)) else {
                continue;
            };
            let end = end.copied().unwrap_or(profile.end_time);
            nodes[node].self_us += (end - start).max(0.0);
        }
        for &at in order.iter().rev() {
            nodes[at].total_us += nodes[at].self_us;
            if let Some(parent) = nodes[at].parent {
                nodes[parent].total_us += nodes[at].total_us;
            }
        }
        let mut tree = Self {
            nodes,
            order,
            functions,
            duration_us: (profile.end_time - profile.start_time).max(0.0),
            samples: profile.samples.len(),
        };
        tree.add_function_times(root);
        Ok(tree)
    }

    /// Adds each node's time to its function, its total only where no caller of the same
    /// function holds it already, so recursion counts once.
    fn add_function_times(&mut self, root: usize) {
        let mut open: HashMap<usize, usize> = HashMap::new();
        let mut stack = vec![(root, false)];
        while let Some((at, leaving)) = stack.pop() {
            let function = self.nodes[at].function;
            if leaving {
                if let Some(count) = open.get_mut(&function) {
                    *count -= 1;
                }
                continue;
            }
            let outermost = open.get(&function).is_none_or(|count| *count == 0);
            let (self_us, total_us) = (self.nodes[at].self_us, self.nodes[at].total_us);
            let entry = &mut self.functions[function];
            entry.self_us += self_us;
            if outermost {
                entry.total_us += total_us;
            }
            *open.entry(function).or_default() += 1;
            stack.push((at, true));
            stack.extend(self.nodes[at].children.iter().map(|child| (*child, false)));
        }
    }

    /// The page's own functions, the ones that ran longest themselves first: those a summary
    /// names and maps.
    pub(crate) fn hottest(&self) -> Vec<usize> {
        let mut hottest: Vec<usize> = (0..self.functions.len())
            .filter(|at| self.functions[*at].special.is_none())
            .collect();
        hottest.sort_by(|a, b| {
            self.functions[*b]
                .self_us
                .total_cmp(&self.functions[*a].self_us)
        });
        hottest
    }

    /// The summary of the profile, each function at `places[index]`, sampled every
    /// `interval_us` microseconds.
    pub(crate) fn summary(&self, places: &[Place], interval_us: u32) -> Value {
        let special = |kind: Special| -> f64 {
            self.functions
                .iter()
                .filter(|function| function.special == Some(kind))
                .map(|function| function.self_us)
                .sum()
        };
        let (gc, idle, program) = (
            special(Special::GarbageCollector),
            special(Special::Idle),
            special(Special::Program),
        );
        let (mut project, mut library, mut mapped) = (0.0, 0.0, 0.0);
        for (function, place) in self.functions.iter().zip(places) {
            if function.special.is_some() {
                continue;
            }
            match is_library(&place.file) {
                true => library += function.self_us,
                false => project += function.self_us,
            }
            if place.mapped {
                mapped += function.self_us;
            }
        }
        let sampled = gc + idle + program + project + library;
        let share = |part: f64| percent(part, sampled);
        let hottest = self.hottest();
        let mut longest = hottest.clone();
        longest.sort_by(|a, b| {
            self.functions[*b]
                .total_us
                .total_cmp(&self.functions[*a].total_us)
        });
        let entries = |ranked: &[usize]| -> Vec<Entry<'_>> {
            ranked
                .iter()
                .take(TOP)
                .map(|at| self.entry(*at, &places[*at]))
                .collect()
        };
        json!({
            "duration_ms": millis(self.duration_us),
            "samples": self.samples,
            "interval_us": interval_us,
            "time_ms": { "project": millis(project), "library": millis(library), "gc": millis(gc), "idle": millis(idle), "program": millis(program) },
            "share_pct": { "project": share(project), "library": share(library), "gc": share(gc), "idle": share(idle), "program": share(program) },
            "mapped_pct": percent(mapped, project + library),
            "self": entries(&hottest),
            "total": entries(&longest),
            "untrusted": true,
        })
    }

    /// The profile of a worker or frame of another site in brief: its [`BRIEF_TOP`] functions
    /// that ran longest themselves, where they ran, since the page's source maps never read its
    /// scripts.
    pub(crate) fn brief(&self) -> Value {
        let places: Vec<Place> = self
            .functions
            .iter()
            .map(|function| Place::generated(&function.frame()))
            .collect();
        let hottest = self.hottest();
        let script_us: f64 = hottest.iter().map(|at| self.functions[*at].self_us).sum();
        let entries: Vec<Entry<'_>> = hottest
            .iter()
            .take(BRIEF_TOP)
            .map(|at| self.entry(*at, &places[*at]))
            .collect();
        json!({
            "duration_ms": millis(self.duration_us),
            "samples": self.samples,
            "script_ms": millis(script_us),
            "self": entries,
        })
    }

    fn entry<'a>(&'a self, at: usize, place: &'a Place) -> Entry<'a> {
        let function = &self.functions[at];
        Entry {
            function: &function.name,
            file: &place.file,
            line: place.line,
            column: place.column,
            self_ms: millis(function.self_us),
            total_ms: millis(function.total_us),
            mapped: place.mapped,
            library: is_library(&place.file),
        }
    }

    /// The functions `query` names, who calls them and what they call from outside the group
    /// they form, and the hottest stacks through them, each function at `places[index]`.
    pub(crate) fn inspect(&self, query: &CpuQuery, places: &[Place]) -> Value {
        let matches = |at: usize| {
            let function = &self.functions[at];
            let place = &places[at];
            function.special.is_none()
                && query
                    .function
                    .as_ref()
                    .is_none_or(|name| function.name == *name)
                && query.file.as_ref().is_none_or(|file| {
                    place.file.contains(file.as_str()) || function.url.contains(file.as_str())
                })
        };
        let group: HashSet<usize> = (0..self.functions.len())
            .filter(|at| matches(*at))
            .collect();
        let in_group = |node: usize| group.contains(&self.nodes[node].function);
        let mut callers: HashMap<usize, f64> = HashMap::new();
        let mut callees: HashMap<usize, f64> = HashMap::new();
        let mut through = vec![false; self.nodes.len()];
        for &at in &self.order {
            let node = &self.nodes[at];
            let inherited = node.parent.is_some_and(|parent| through[parent]);
            through[at] = inherited || in_group(at);
            if !in_group(at) {
                continue;
            }
            if let Some(parent) = node.parent.filter(|parent| !in_group(*parent)) {
                *callers.entry(self.nodes[parent].function).or_default() += node.total_us;
            }
            for &child in node.children.iter().filter(|child| !in_group(**child)) {
                *callees.entry(self.nodes[child].function).or_default() +=
                    self.nodes[child].total_us;
            }
        }
        let limit = query
            .limit
            .unwrap_or(DEFAULT_INSPECT_LIMIT)
            .min(MAX_INSPECT_LIMIT);
        let mut matched: Vec<usize> = group.iter().copied().collect();
        matched.sort_by(|a, b| {
            self.functions[*b]
                .total_us
                .total_cmp(&self.functions[*a].total_us)
        });
        let weighted = |times: HashMap<usize, f64>| -> Vec<Weighted<'_>> {
            let mut times: Vec<(usize, f64)> = times.into_iter().collect();
            times.sort_by(|a, b| b.1.total_cmp(&a.1));
            times
                .into_iter()
                .take(limit)
                .map(|(at, us)| Weighted {
                    function: &self.functions[at].name,
                    file: &places[at].file,
                    line: places[at].line,
                    ms: millis(us),
                })
                .collect()
        };
        let mut hot: Vec<usize> = (0..self.nodes.len())
            .filter(|at| through[*at] && self.nodes[*at].self_us > 0.0)
            .collect();
        hot.sort_by(|a, b| self.nodes[*b].self_us.total_cmp(&self.nodes[*a].self_us));
        let stacks: Vec<Value> = hot
            .into_iter()
            .take(MAX_STACKS)
            .map(|leaf| json!({ "ms": millis(self.nodes[leaf].self_us), "frames": self.stack(leaf, places) }))
            .collect();
        json!({
            "matched": matched.iter().take(limit).map(|at| self.entry(*at, &places[*at])).collect::<Vec<_>>(),
            "more": matched.len().saturating_sub(limit),
            "callers": weighted(callers),
            "callees": weighted(callees),
            "stacks": stacks,
            "untrusted": true,
        })
    }

    /// The frames from node `leaf` up to the profile's root, innermost first, as `name file:line`.
    fn stack(&self, leaf: usize, places: &[Place]) -> Vec<String> {
        let mut frames = Vec::new();
        let mut at = Some(leaf);
        while let Some(node) = at {
            let function = self.nodes[node].function;
            if self.functions[function].special != Some(Special::Root) {
                let place = &places[function];
                frames.push(format!(
                    "{} {}:{}",
                    self.functions[function].name, place.file, place.line
                ));
            }
            at = self.nodes[node].parent;
            if frames.len() == MAX_STACK_FRAMES {
                break;
            }
        }
        frames
    }
}

/// The nodes under `root`, each parent before its children; a node seen twice is left out.
fn preorder(nodes: &[Node], root: usize) -> Vec<usize> {
    let mut seen = vec![false; nodes.len()];
    let mut order = Vec::with_capacity(nodes.len());
    let mut stack = vec![root];
    while let Some(at) = stack.pop() {
        if mem::replace(&mut seen[at], true) {
            continue;
        }
        order.push(at);
        stack.extend(nodes[at].children.iter().rev());
    }
    order
}

/// `micros` in milliseconds, to a tenth. Adding zero turns the `-0.0` of an empty sum, or of a
/// rounded tiny negative, into `0.0`.
pub(crate) fn millis(micros: f64) -> f64 {
    (micros / MICROS_PER_TENTH_MS).round() / TENTHS + 0.0
}

/// `part` of `whole` in percent, to a tenth; none of nothing.
fn percent(part: f64, whole: f64) -> f64 {
    match whole > 0.0 {
        true => (part / whole * PERCENT * TENTHS).round() / TENTHS,
        false => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::origin::Location;

    const APP: &str = "http://localhost:5173/src/app.js";
    const VENDOR: &str = "http://localhost:5173/node_modules/.vite/deps/react.js";

    /// `(root)` calls `main` (app, line 0), which calls `render` (vendor, line 9) and `burn`
    /// (app, line 4); `burn` recurses once. Then the program and the garbage collector, and
    /// idle time. Samples are 1 ms apart except where noted.
    fn profile() -> Profile {
        let frame = |name: &str, url: &str, line: i64| json!({ "functionName": name, "scriptId": if url.is_empty() { "0" } else { "7" }, "url": url, "lineNumber": line, "columnNumber": 2 });
        serde_json::from_value(json!({
            "nodes": [
                { "id": 1, "callFrame": frame(ROOT, "", -1), "children": [2, 6, 7, 8] },
                { "id": 2, "callFrame": frame("main", APP, 0), "children": [3, 4] },
                { "id": 3, "callFrame": frame("render", VENDOR, 9) },
                { "id": 4, "callFrame": frame("burn", APP, 4), "children": [5] },
                { "id": 5, "callFrame": frame("burn", APP, 4) },
                { "id": 6, "callFrame": frame(PROGRAM, "", -1) },
                { "id": 7, "callFrame": frame(GARBAGE_COLLECTOR, "", -1) },
                { "id": 8, "callFrame": frame(IDLE, "", -1) },
            ],
            "startTime": 0,
            "endTime": 12000,
            "samples":    [2,    4,    5,    5,    5,    3,    6,    7,    8,    8],
            "timeDeltas": [1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000],
        }))
        .unwrap()
    }

    fn tree() -> Tree {
        Tree::of(profile()).unwrap()
    }

    /// Each function at its generated place, `mapped` where `mapped` names it.
    fn places(tree: &Tree, mapped: &[&str]) -> Vec<Place> {
        tree.functions
            .iter()
            .map(|function| Place {
                file: match mapped.contains(&function.name.as_str()) {
                    true => format!("src/{}.ts", function.name),
                    false => Location::new(&function.url, 1, 1, None).file,
                },
                line: function.line + 1,
                column: function.column + 1,
                mapped: mapped.contains(&function.name.as_str()),
            })
            .collect()
    }

    fn function<'a>(tree: &'a Tree, name: &str) -> &'a Function {
        tree.functions
            .iter()
            .find(|function| function.name == name)
            .unwrap()
    }

    #[test_case("main", 1000.0, 6000.0 ; "a_caller_counts_its_callees_in_its_total")]
    #[test_case("burn", 4000.0, 4000.0 ; "recursion_counts_once_in_the_total")]
    #[test_case("render", 1000.0, 1000.0 ; "a_leaf")]
    #[test_case(IDLE, 3000.0, 3000.0 ; "the_last_sample_runs_to_the_profiles_end")]
    fn self_and_total_time_weigh_each_sample_by_the_time_to_the_next(
        name: &str,
        self_us: f64,
        total_us: f64,
    ) {
        let tree = tree();

        let function = function(&tree, name);

        assert_eq!((function.self_us, function.total_us), (self_us, total_us));
    }

    #[test]
    fn uneven_deltas_weigh_samples_unevenly() {
        let mut profile = profile();
        profile.time_deltas[2] = 5000.0;

        let tree = Tree::of(profile).unwrap();

        assert_eq!(function(&tree, "burn").self_us, 8000.0);
        assert_eq!(function(&tree, "main").self_us, 1000.0);
    }

    #[test]
    fn the_summary_splits_the_time_and_ranks_the_pages_functions() {
        let tree = tree();
        let places = places(&tree, &["burn"]);

        let summary = tree.summary(&places, 100);

        assert_eq!(summary["duration_ms"], json!(12.0));
        assert_eq!(summary["samples"], json!(10));
        assert_eq!(
            summary["time_ms"],
            json!({ "project": 5.0, "library": 1.0, "gc": 1.0, "idle": 3.0, "program": 1.0 })
        );
        assert_eq!(summary["share_pct"]["idle"], json!(27.3));
        assert_eq!(summary["mapped_pct"], json!(66.7));
        assert_eq!(
            summary["self"][0],
            json!({ "function": "burn", "file": "src/burn.ts", "line": 5, "column": 3, "self_ms": 4.0, "total_ms": 4.0, "mapped": true })
        );
        assert_eq!(summary["total"][0]["function"], json!("main"));
        assert_eq!(summary["self"][2]["library"], json!(true));
        let named: Vec<&Value> = summary["self"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["function"])
            .collect();
        assert_eq!(named, [&json!("burn"), &json!("main"), &json!("render")]);
    }

    #[test]
    fn a_summary_lists_at_most_the_top_functions() {
        let children: Vec<u64> = (2..TOP as u64 + 5).collect();
        let mut nodes = vec![
            json!({ "id": 1, "callFrame": { "functionName": ROOT, "url": "" }, "children": children }),
        ];
        nodes.extend(children.iter().map(|id| json!({ "id": id, "callFrame": { "functionName": format!("f{id}"), "url": APP, "lineNumber": id } })));
        let profile: Profile = serde_json::from_value(json!({
            "nodes": nodes, "startTime": 0, "endTime": 100,
            "samples": children, "timeDeltas": vec![1; children.len()],
        }))
        .unwrap();
        let tree = Tree::of(profile).unwrap();

        let summary = tree.summary(&places(&tree, &[]), 100);

        assert_eq!(summary["self"].as_array().unwrap().len(), TOP);
        assert_eq!(summary["mapped_pct"], json!(0.0));
    }

    #[test]
    fn a_brief_names_where_the_hottest_functions_ran() {
        let brief = tree().brief();

        assert_eq!(brief["script_ms"], json!(6.0));
        assert_eq!(
            brief["self"][0],
            json!({ "function": "burn", "file": "src/app.js", "line": 5, "column": 3, "self_ms": 4.0, "total_ms": 4.0, "mapped": false })
        );
        assert_eq!(brief["self"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_profile_without_a_root_is_refused() {
        let profile: Profile = serde_json::from_value(json!({
            "nodes": [
                { "id": 1, "callFrame": { "functionName": "a" }, "children": [2] },
                { "id": 2, "callFrame": { "functionName": "b" }, "children": [1] },
            ],
            "startTime": 0, "endTime": 1,
        }))
        .unwrap();

        assert_eq!(Tree::of(profile).err(), Some(ProfileError::NoRoot));
    }

    #[test]
    fn inspecting_a_function_lists_its_callers_callees_and_hottest_stacks() {
        let tree = tree();
        let places = places(&tree, &[]);
        let query = CpuQuery {
            function: Some("main".to_owned()),
            ..CpuQuery::default()
        };

        let inspected = tree.inspect(&query, &places);

        assert_eq!(inspected["matched"][0]["total_ms"], json!(6.0));
        assert_eq!(
            inspected["callers"],
            json!([{ "function": ROOT, "file": "", "line": 1, "ms": 6.0 }])
        );
        assert_eq!(
            inspected["callees"],
            json!([
                { "function": "burn", "file": "src/app.js", "line": 5, "ms": 4.0 },
                { "function": "render", "file": "node_modules/.vite/deps/react.js", "line": 10, "ms": 1.0 },
            ])
        );
        assert_eq!(
            inspected["stacks"][0],
            json!({ "ms": 3.0, "frames": ["burn src/app.js:5", "burn src/app.js:5", "main src/app.js:1"] })
        );
    }

    #[test]
    fn inspecting_a_file_takes_every_function_in_it_as_one_group() {
        let tree = tree();
        let places = places(&tree, &["burn"]);
        let query = CpuQuery {
            file: Some("app".to_owned()),
            limit: Some(1),
            ..CpuQuery::default()
        };

        let inspected = tree.inspect(&query, &places);

        assert_eq!(inspected["matched"][0]["function"], json!("main"));
        assert_eq!(inspected["more"], json!(1));
        assert_eq!(inspected["callees"][0]["function"], json!("render"));
        assert_eq!(inspected["callers"][0]["function"], json!(ROOT));
    }
}
