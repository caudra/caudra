//! A V8 sampling heap profile, as `HeapProfiler.stopSampling` answers and a `.heapprofile` file
//! holds, read bottom up: how many bytes each function allocated itself, with what it called,
//! and who called it to.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Value, json};

use super::cpu::{Place, TOP};
use crate::network::{COVERAGE, StackFrame};
use crate::origin::is_library;

const ANONYMOUS: &str = "(anonymous)";
const TOP_CALLERS: usize = 3;
const PERCENT: f64 = 100.0;
const TENTHS: f64 = 10.0;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SamplingProfile {
    head: SamplingNode,
    #[serde(default)]
    samples: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SamplingNode {
    call_frame: CallFrame,
    #[serde(default)]
    self_size: f64,
    #[serde(default)]
    children: Vec<SamplingNode>,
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

/// One function of the page, every node of the profile at the same place in the same script.
#[derive(Debug, Clone, PartialEq)]
struct Allocator {
    name: String,
    url: String,
    script: String,
    line: u32,
    column: u32,
    /// What V8 counts apart from the page's functions, such as `(root)` or `(V8 API)`.
    special: bool,
    self_bytes: f64,
    /// Its bytes with what it called, each node counted once however deep it recursed.
    total_bytes: f64,
    /// The bytes it allocated itself, by the function that called it.
    callers: HashMap<usize, f64>,
}

struct Node {
    function: usize,
    children: Vec<usize>,
    self_bytes: f64,
    total_bytes: f64,
}

/// A sampling heap profile indexed by function.
pub(crate) struct Allocations {
    functions: Vec<Allocator>,
    samples: usize,
}

impl Allocations {
    pub(crate) fn of(profile: SamplingProfile) -> Self {
        let mut functions: Vec<Allocator> = Vec::new();
        let mut known: HashMap<(String, String, u32, u32), usize> = HashMap::new();
        let mut nodes: Vec<Node> = Vec::new();
        let mut parents: Vec<Option<usize>> = Vec::new();
        let mut stack = vec![(&profile.head, None)];
        while let Some((sampled, parent)) = stack.pop() {
            let frame = &sampled.call_frame;
            let line = u32::try_from(frame.line_number).unwrap_or_default();
            let column = u32::try_from(frame.column_number).unwrap_or_default();
            let name = match frame.function_name.as_str() {
                "" => ANONYMOUS,
                name => name,
            };
            let key = (name.to_owned(), frame.url.clone(), line, column);
            let function = *known.entry(key).or_insert_with(|| {
                functions.push(Allocator {
                    name: name.to_owned(),
                    url: frame.url.clone(),
                    script: frame.script_id.clone(),
                    line,
                    column,
                    special: frame.url.is_empty() && name.starts_with('('),
                    self_bytes: 0.0,
                    total_bytes: 0.0,
                    callers: HashMap::new(),
                });
                functions.len() - 1
            });
            let at = nodes.len();
            nodes.push(Node {
                function,
                children: Vec::new(),
                self_bytes: sampled.self_size.max(0.0),
                total_bytes: 0.0,
            });
            parents.push(parent);
            if let Some(parent) = parent {
                nodes[parent].children.push(at);
            }
            stack.extend(sampled.children.iter().map(|child| (child, Some(at))));
        }
        for at in (0..nodes.len()).rev() {
            nodes[at].total_bytes += nodes[at].self_bytes;
            if let Some(parent) = parents[at] {
                nodes[parent].total_bytes += nodes[at].total_bytes;
                let caller = nodes[parent].function;
                let own = &nodes[at];
                *functions[own.function].callers.entry(caller).or_default() += own.self_bytes;
            }
        }
        let mut allocations = Self {
            functions,
            samples: profile.samples.len(),
        };
        allocations.add_function_bytes(&nodes);
        allocations
    }

    /// Adds each node's bytes to its function, its total only where no caller of the same
    /// function holds it already, so recursion counts once.
    fn add_function_bytes(&mut self, nodes: &[Node]) {
        let mut open: HashMap<usize, usize> = HashMap::new();
        let mut stack = vec![(0, false)];
        while let Some((at, leaving)) = stack.pop() {
            let function = nodes[at].function;
            if leaving {
                if let Some(count) = open.get_mut(&function) {
                    *count -= 1;
                }
                continue;
            }
            let outermost = open.get(&function).is_none_or(|count| *count == 0);
            let entry = &mut self.functions[function];
            entry.self_bytes += nodes[at].self_bytes;
            if outermost {
                entry.total_bytes += nodes[at].total_bytes;
            }
            *open.entry(function).or_default() += 1;
            stack.push((at, true));
            stack.extend(nodes[at].children.iter().map(|child| (*child, false)));
        }
    }

    /// Each function's generated place, as a stack frame the page's source maps read.
    pub(crate) fn frames(&self) -> Vec<StackFrame> {
        self.functions
            .iter()
            .map(|function| StackFrame {
                function: function.name.clone(),
                url: function.url.clone(),
                script: function.script.clone(),
                line: function.line,
                column: function.column,
            })
            .collect()
    }

    /// The page's own functions that allocated most themselves, first.
    fn largest(&self) -> Vec<usize> {
        let mut largest: Vec<usize> = (0..self.functions.len())
            .filter(|at| !self.functions[*at].special && self.functions[*at].self_bytes > 0.0)
            .collect();
        largest.sort_by(|a, b| {
            self.functions[*b]
                .self_bytes
                .total_cmp(&self.functions[*a].self_bytes)
        });
        largest
    }

    /// Function `at`'s callers that allocated through it most, first.
    fn callers(&self, at: usize) -> Vec<usize> {
        let mut callers: Vec<(usize, f64)> = self.functions[at]
            .callers
            .iter()
            .map(|(caller, bytes)| (*caller, *bytes))
            .filter(|(caller, bytes)| *bytes > 0.0 && !self.functions[*caller].special)
            .collect();
        callers.sort_by(|a, b| b.1.total_cmp(&a.1));
        callers
            .into_iter()
            .take(TOP_CALLERS)
            .map(|(caller, _)| caller)
            .collect()
    }

    /// The functions a summary names: those that allocated most, and their main callers.
    pub(crate) fn summary_functions(&self) -> Vec<usize> {
        let mut named = Vec::new();
        for at in self.largest().into_iter().take(TOP) {
            named.push(at);
            named.extend(self.callers(at));
        }
        named.sort_unstable();
        named.dedup();
        named
    }

    /// The summary of the profile, sampled every `interval_bytes`, each function at
    /// `places[index]`.
    pub(crate) fn summary(&self, places: &[Place], interval_bytes: u32) -> Value {
        let total: f64 = self
            .functions
            .iter()
            .map(|function| function.self_bytes)
            .sum();
        let (mut page, mut mapped) = (0.0, 0.0);
        for (function, place) in self.functions.iter().zip(places) {
            if function.special {
                continue;
            }
            page += function.self_bytes;
            if place.mapped {
                mapped += function.self_bytes;
            }
        }
        let frame = |at: usize| {
            let place = &places[at];
            format!("{} {}:{}", self.functions[at].name, place.file, place.line)
        };
        let largest: Vec<Value> = self
            .largest()
            .into_iter()
            .take(TOP)
            .map(|at| {
                let function = &self.functions[at];
                let place = &places[at];
                let mut entry = json!({
                    "function": function.name,
                    "file": place.file,
                    "line": place.line,
                    "column": place.column,
                    "self_bytes": function.self_bytes.round() as u64,
                    "total_bytes": function.total_bytes.round() as u64,
                    "mapped": place.mapped,
                    "callers": self.callers(at).into_iter().map(frame).collect::<Vec<_>>(),
                });
                if is_library(&place.file) {
                    entry["library"] = json!(true);
                }
                entry
            })
            .collect();
        json!({
            "total_bytes": total.round() as u64,
            "samples": self.samples,
            "interval_bytes": interval_bytes,
            "mapped_pct": percent(mapped, page),
            "self": largest,
            "coverage": COVERAGE,
            "untrusted": true,
        })
    }
}

fn percent(part: f64, whole: f64) -> f64 {
    match whole > 0.0 {
        true => (part / whole * PERCENT * TENTHS).round() / TENTHS,
        false => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::origin::Location;

    const APP: &str = "http://localhost:5173/src/app.js";

    /// `(root)` calls `main`, which allocates 100 bytes and calls `build` twice: once directly,
    /// allocating 400, and once through `build` recursing, allocating 200 more. The V8 API
    /// allocates 50.
    fn profile() -> SamplingProfile {
        let frame = |name: &str, url: &str, line: i64| json!({ "functionName": name, "scriptId": "7", "url": url, "lineNumber": line, "columnNumber": 0 });
        serde_json::from_value(json!({
            "head": { "callFrame": frame("(root)", "", -1), "selfSize": 0, "children": [
                { "callFrame": frame("main", APP, 0), "selfSize": 100, "children": [
                    { "callFrame": frame("build", APP, 9), "selfSize": 400, "children": [
                        { "callFrame": frame("build", APP, 9), "selfSize": 200 },
                    ] },
                ] },
                { "callFrame": frame("(V8 API)", "", -1), "selfSize": 50 },
            ] },
            "samples": [{}, {}, {}],
        }))
        .unwrap()
    }

    fn places(allocations: &Allocations) -> Vec<Place> {
        allocations
            .frames()
            .iter()
            .map(|frame| Place {
                file: Location::new(&frame.url, 1, 1, None).file,
                line: frame.line + 1,
                column: frame.column + 1,
                mapped: frame.function == "build",
            })
            .collect()
    }

    #[test]
    fn the_summary_ranks_the_functions_that_allocated_most_with_their_callers() {
        let allocations = Allocations::of(profile());

        let summary = allocations.summary(&places(&allocations), 32768);

        assert_eq!(summary["total_bytes"], json!(750));
        assert_eq!(summary["samples"], json!(3));
        assert_eq!(
            summary["self"][0],
            json!({ "function": "build", "file": "src/app.js", "line": 10, "column": 1, "self_bytes": 600, "total_bytes": 600, "mapped": true, "callers": ["main src/app.js:1", "build src/app.js:10"] })
        );
        assert_eq!(summary["self"][1]["total_bytes"], json!(700));
        assert_eq!(summary["self"][1]["callers"], json!([]));
        assert_eq!(summary["self"].as_array().unwrap().len(), 2);
        assert_eq!(summary["mapped_pct"], json!(85.7));
    }

    #[test]
    fn the_functions_a_summary_names_include_the_callers() {
        let allocations = Allocations::of(profile());

        let named: Vec<String> = allocations
            .summary_functions()
            .into_iter()
            .map(|at| allocations.functions[at].name.clone())
            .collect();

        assert_eq!(named, ["main", "build"]);
    }
}
