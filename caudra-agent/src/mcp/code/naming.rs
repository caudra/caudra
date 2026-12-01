//! JavaScript names for servers and tools.
//!
//! A server's configured name and a tool's raw MCP name may hold characters an identifier cannot,
//! so each gets one. Assignment walks servers and tools in sorted order, so the same servers
//! always get the same names whatever order they connected in.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use super::view::{ServerView, ToolView};
use crate::code::names::is_reserved;

const PLACEHOLDER: char = '_';
pub const BINDING_SERVER: &str = "server";
const BINDING_METHODS: &str = "methods";
const RESERVED_MARK: char = '_';
const FIRST_DUPLICATE: usize = 2;
const MIN_SUGGESTION_DISTANCE: usize = 2;
const SUGGESTION_LENGTH_DIVISOR: usize = 3;

/// The namespace `name`, a namespace or a server's configured name, had in `started`: bindings
/// as [`Names::binding`] gives them.
pub fn started_namespace(started: &BTreeMap<String, Value>, name: &str) -> Option<String> {
    if started.contains_key(name) {
        return Some(name.to_owned());
    }
    started
        .iter()
        .find(|(_, binding)| binding[BINDING_SERVER] == name)
        .map(|(namespace, _)| namespace.clone())
}

/// The identifier form of `raw`: invalid characters become `_`, and a leading digit or an empty
/// name is prefixed with `_`. A method may be a keyword, as `github.delete` reads.
pub fn identifier(raw: &str) -> String {
    let mut name: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == PLACEHOLDER {
                c
            } else {
                PLACEHOLDER
            }
        })
        .collect();
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        name.insert(0, PLACEHOLDER);
    }
    name
}

#[derive(Clone, Debug, Default)]
struct Namespace {
    server: String,
    /// Method name to raw tool name, so iteration is in method order.
    methods: BTreeMap<String, String>,
    by_raw: HashMap<String, String>,
}

/// Every server's namespace and every tool's method name.
#[derive(Clone, Debug, Default)]
pub struct Names {
    by_namespace: BTreeMap<String, Namespace>,
    by_server: HashMap<String, String>,
}

impl Names {
    pub fn new(servers: &[ServerView]) -> Self {
        let mut sorted: Vec<&ServerView> = servers.iter().collect();
        sorted.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        let mut names = Self::default();
        for server in sorted {
            let namespace = unique(namespace_base(&server.name), |candidate| {
                names.by_namespace.contains_key(candidate)
            });
            let mut raw_tools: Vec<&str> =
                server.tools.iter().map(|tool| tool.name.as_str()).collect();
            raw_tools.sort_unstable();
            let mut entry = Namespace {
                server: server.name.clone(),
                ..Namespace::default()
            };
            for raw in raw_tools {
                let method = unique(identifier(raw), |candidate| {
                    entry.methods.contains_key(candidate)
                });
                entry.by_raw.insert(raw.to_owned(), method.clone());
                entry.methods.insert(method, raw.to_owned());
            }
            names
                .by_server
                .insert(server.name.clone(), namespace.clone());
            names.by_namespace.insert(namespace, entry);
        }
        names
    }

    pub fn namespace(&self, server: &str) -> Option<&str> {
        self.by_server.get(server).map(String::as_str)
    }

    pub fn server(&self, namespace: &str) -> Option<&str> {
        self.by_namespace
            .get(namespace)
            .map(|entry| entry.server.as_str())
    }

    pub fn tool(&self, server: &str, raw_tool: &str) -> Option<&str> {
        let namespace = self.by_server.get(server)?;
        self.by_namespace
            .get(namespace)?
            .by_raw
            .get(raw_tool)
            .map(String::as_str)
    }

    pub fn raw_tool(&self, namespace: &str, method: &str) -> Option<&str> {
        self.by_namespace
            .get(namespace)?
            .methods
            .get(method)
            .map(String::as_str)
    }

    /// `(namespace, server)` pairs in namespace order.
    pub fn namespaces(&self) -> impl Iterator<Item = (&str, &str)> {
        self.by_namespace
            .iter()
            .map(|(namespace, entry)| (namespace.as_str(), entry.server.as_str()))
    }

    /// What `namespace` names: its server, and the raw tool each method calls.
    pub fn binding(&self, namespace: &str) -> Option<Value> {
        let entry = self.by_namespace.get(namespace)?;
        Some(json!({ BINDING_SERVER: entry.server, BINDING_METHODS: entry.methods }))
    }

    /// `(method, raw tool)` pairs of one namespace in method order.
    pub fn methods(&self, namespace: &str) -> impl Iterator<Item = (&str, &str)> {
        self.by_namespace
            .get(namespace)
            .into_iter()
            .flat_map(|entry| &entry.methods)
            .map(|(method, raw)| (method.as_str(), raw.as_str()))
    }

    /// `server`'s tools paired with their method names, in method order.
    pub fn tools<'a>(&'a self, server: &'a ServerView) -> Vec<(&'a str, &'a ToolView)> {
        let mut tools: Vec<(&str, &ToolView)> = server
            .tools
            .iter()
            .filter_map(|tool| Some((self.tool(&server.name, &tool.name)?, tool)))
            .collect();
        tools.sort_unstable_by_key(|(method, _)| *method);
        tools
    }

    pub fn suggest_namespace(&self, name: &str) -> Option<&str> {
        closest(name, self.by_namespace.keys().map(String::as_str))
    }

    pub fn suggest_tool(&self, namespace: &str, name: &str) -> Option<&str> {
        closest(name, self.methods(namespace).map(|(method, _)| method))
    }
}

fn namespace_base(server: &str) -> String {
    let mut base = identifier(server);
    if is_reserved(&base) {
        base.push(RESERVED_MARK);
    }
    base
}

fn unique(base: String, taken: impl Fn(&str) -> bool) -> String {
    if !taken(&base) {
        return base;
    }
    let mut suffix = FIRST_DUPLICATE;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !taken(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

/// The nearest candidate, first in order on a tie, when it is close enough to be a typo.
pub(crate) fn closest<'a>(
    name: &str,
    candidates: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    let limit = (name.chars().count() / SUGGESTION_LENGTH_DIVISOR).max(MIN_SUGGESTION_DISTANCE);
    candidates
        .map(|candidate| (edit_distance(name, candidate), candidate))
        .filter(|(distance, _)| *distance <= limit)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

fn edit_distance(from: &str, to: &str) -> usize {
    let to: Vec<char> = to.chars().collect();
    let mut row: Vec<usize> = (0..=to.len()).collect();
    for (index, from_char) in from.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = index + 1;
        for (column, to_char) in to.iter().enumerate() {
            let above = row[column + 1];
            row[column + 1] = (above + 1)
                .min(row[column] + 1)
                .min(diagonal + usize::from(from_char != *to_char));
            diagonal = above;
        }
    }
    row[to.len()]
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::mcp::code::view::ServerState;

    pub(in crate::mcp::code) fn tool(name: &str) -> ToolView {
        ToolView {
            name: name.to_owned(),
            title: None,
            description: String::new(),
            input_schema: json!({"type": "object"}),
            output_schema: None,
            read_only: false,
        }
    }

    pub(in crate::mcp::code) fn server(name: &str, tools: Vec<ToolView>) -> ServerView {
        ServerView {
            name: name.to_owned(),
            title: None,
            state: ServerState::Connected,
            instructions: None,
            tools,
            resources: false,
        }
    }

    #[test_case("list_issues", "list_issues" ; "already_valid")]
    #[test_case("list-issues", "list_issues" ; "dash")]
    #[test_case("files.read", "files_read" ; "dot")]
    #[test_case("1password", "_1password" ; "leading_digit")]
    #[test_case("delete", "delete" ; "keyword")]
    #[test_case("", "_" ; "empty")]
    #[test_case("_", "_" ; "underscore")]
    #[test_case("café", "caf_" ; "non_ascii")]
    fn identifier_maps_to_an_identifier(raw: &str, expected: &str) {
        assert_eq!(identifier(raw), expected);
    }

    #[test_case("search", "search_" ; "helper")]
    #[test_case("decide", "decide_" ; "decision_helper")]
    #[test_case("history", "history_" ; "module_namespace")]
    #[test_case("Math", "Math_" ; "global")]
    #[test_case("console", "console_" ; "prelude_global")]
    #[test_case("delete", "delete_" ; "keyword")]
    #[test_case("my-server", "my_server" ; "dash")]
    fn a_namespace_avoids_reserved_names(server_name: &str, expected: &str) {
        let names = Names::new(&[server(server_name, Vec::new())]);
        assert_eq!(names.namespace(server_name), Some(expected));
        assert_eq!(names.server(expected), Some(server_name));
    }

    #[test_case(&["a-b", "a_b"] ; "sorted")]
    #[test_case(&["a_b", "a-b"] ; "reversed")]
    fn colliding_namespaces_are_numbered_in_name_order(order: &[&str]) {
        let servers: Vec<ServerView> = order.iter().map(|name| server(name, Vec::new())).collect();
        let names = Names::new(&servers);
        assert_eq!(names.namespace("a-b"), Some("a_b"));
        assert_eq!(names.namespace("a_b"), Some("a_b_2"));
    }

    #[test_case(&["get-item", "get.item", "get_item"] ; "sorted")]
    #[test_case(&["get_item", "get.item", "get-item"] ; "reversed")]
    fn colliding_methods_are_numbered_in_raw_name_order(order: &[&str]) {
        let names = Names::new(&[server("srv", order.iter().copied().map(tool).collect())]);
        assert_eq!(names.tool("srv", "get-item"), Some("get_item"));
        assert_eq!(names.tool("srv", "get.item"), Some("get_item_2"));
        assert_eq!(names.tool("srv", "get_item"), Some("get_item_3"));
        assert_eq!(names.raw_tool("srv", "get_item_2"), Some("get.item"));
    }

    #[test]
    fn namespaces_iterate_in_namespace_order() {
        let names = Names::new(&[server("zeta", Vec::new()), server("alpha", Vec::new())]);
        let listed: Vec<(&str, &str)> = names.namespaces().collect();
        assert_eq!(listed, [("alpha", "alpha"), ("zeta", "zeta")]);
    }

    #[test_case("githb", Some("github") ; "typo")]
    #[test_case("linear", None ; "too_far")]
    #[test_case("Math", Some("Math_") ; "renamed_global")]
    fn suggest_namespace_finds_near_misses(name: &str, expected: Option<&str>) {
        let names = Names::new(&[server("github", Vec::new()), server("Math", Vec::new())]);
        assert_eq!(names.suggest_namespace(name), expected);
    }

    #[test_case("list_issue", Some("list_issues") ; "typo")]
    #[test_case("create_pull_request", None ; "too_far")]
    fn suggest_tool_finds_near_misses(name: &str, expected: Option<&str>) {
        let names = Names::new(&[server(
            "github",
            vec![tool("list_issues"), tool("get_issue")],
        )]);
        assert_eq!(names.suggest_tool("github", name), expected);
    }
}
