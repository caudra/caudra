use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use caudra_lua_macro::{lua_class, lua_fn, lua_table};
use mlua::{Lua, MultiValue, Value as LuaValue};
use regex::Regex;
use workcell_syntax_runtime::{
    Point, PredicateArg, Query, QueryCapture, QueryErrorKind, QueryOptions, SyntaxError,
    SyntaxRuntime, abi::QueryError,
};

use crate::docs::{FnDoc, ParamDoc};
use crate::language::grammar_for_name;

use super::node::LuaNode;
use super::syntax_error;

const QUERY_PARSE_ERROR_MSG: &str = "query parse error";
const QUERY_FAILED_MSG: &str = "query failed";

#[allow(non_upper_case_globals)]
const iter_captures__doc: FnDoc = FnDoc {
    name: "iter_captures",
    args: "{node}, {source}, {start_row?}, {stop_row?}",
    desc: "Iterates over every capture matched by this query. Each call to the returned iterator yields `(capture_index, node, metadata, match, active)`. Use this when you care about individual captures rather than whole pattern matches.",
    params: &[
        ParamDoc {
            name: "{node}",
            ty: "Node",
            desc: "Root node to search within.",
        },
        ParamDoc {
            name: "{source}",
            ty: "string",
            desc: "Source text the tree was parsed from.",
        },
        ParamDoc {
            name: "{start_row?}",
            ty: "integer",
            desc: "Only match rows >= this value (0-based).",
        },
        ParamDoc {
            name: "{stop_row?}",
            ty: "integer",
            desc: "Only match rows < this value (0-based).",
        },
    ],
    returns: "(function) Iterator yielding (integer, Node, table, table, integer).",
    guard: None,
    example: "local q = caudra.treesitter.query.parse(\"lua\", \"(identifier) @id\")\nfor idx, node, meta in q:iter_captures(root, source) do\n  print(idx, node:type())\nend",
};

#[allow(non_upper_case_globals)]
const iter_matches__doc: FnDoc = FnDoc {
    name: "iter_matches",
    args: "{node}, {source}, {start_row?}, {stop_row?}",
    desc: "Iterates over every full pattern match in this query. Each call to the returned iterator yields `(pattern_index, captures, metadata, active)` where captures is a table keyed by capture index. Use this when you need all captures for a pattern together.",
    params: &[
        ParamDoc {
            name: "{node}",
            ty: "Node",
            desc: "Root node to search within.",
        },
        ParamDoc {
            name: "{source}",
            ty: "string",
            desc: "Source text the tree was parsed from.",
        },
        ParamDoc {
            name: "{start_row?}",
            ty: "integer",
            desc: "Only match rows >= this value (0-based).",
        },
        ParamDoc {
            name: "{stop_row?}",
            ty: "integer",
            desc: "Only match rows < this value (0-based).",
        },
    ],
    returns: "(function) Iterator yielding (integer, table, table, integer).",
    guard: None,
    example: "local q = caudra.treesitter.query.parse(\"lua\", \"(function_declaration name: (identifier) @name)\"\n)\nfor pat, captures, meta in q:iter_matches(root, source) do\n  for cap_idx, nodes in pairs(captures) do\n    print(nodes[1]:type())\n  end\nend",
};

pub(crate) struct LuaQuery {
    pub(crate) inner: Arc<Query>,
}

fn query_fields<F: mlua::UserDataFields<LuaQuery>>(fields: &mut F) {
    fields.add_field_method_get("captures", |lua, this| {
        let tbl = lua.create_table()?;
        for (i, name) in this.inner.capture_names().iter().enumerate() {
            tbl.raw_set(i + 1, name.as_str())?;
        }
        Ok(tbl)
    });

    fields.add_field_method_get("info", |lua, _| lua.create_table());
}

fn query_methods<M: mlua::UserDataMethods<LuaQuery>>(methods: &mut M) {
    methods.add_method("iter_captures", |lua, this, args: MultiValue| {
        let parsed = IterArgs::parse(args, "iter_captures")?;
        let results = collect_captures(&this.inner, &parsed)?;
        stateful_iter(lua, results)
    });

    methods.add_method("iter_matches", |lua, this, args: MultiValue| {
        let parsed = IterArgs::parse(args, "iter_matches")?;
        let results = collect_matches(&this.inner, &parsed)?;
        stateful_iter(lua, results)
    });
}

lua_class! {
    /// A compiled tree-sitter query.
    ///
    /// Get one by calling `caudra.treesitter.query.parse(lang, query_string)`.
    /// Then use `:iter_captures()` or `:iter_matches()` to run it against a syntax tree.
    ///
    /// ```lua
    /// local q = caudra.treesitter.query.parse("lua", "(identifier) @id")
    /// for idx, node, meta in q:iter_captures(root, source) do
    ///   print(node:type())
    /// end
    /// ```
    "caudra.treesitter.Query" => LuaQuery, QUERY_DOCS [manual iter_captures, manual iter_matches] fields query_fields, extra query_methods
}

/// Compiles a tree-sitter query string for {lang}.
/// Throws if the language is unknown or the query has a syntax error.
///
/// @param lang string Language name, e.g. `"lua"`.
/// @param query string Tree-sitter S-expression query.
/// @return (Query) Compiled query object.
/// @example
/// local q = caudra.treesitter.query.parse("lua", "(identifier) @id")
#[lua_fn]
fn parse(_lua: &Lua, lang: String, query: String) -> mlua::Result<LuaQuery> {
    let grammar = grammar_for_name(&lang)
        .ok_or_else(|| mlua::Error::runtime(format!("unknown language: {lang}")))?;
    let q = SyntaxRuntime::shared()
        .and_then(|runtime| runtime.query(grammar, &query))
        .map_err(|error| match error {
            SyntaxError::Query(error) => mlua::Error::runtime(format!(
                "{QUERY_PARSE_ERROR_MSG}: {}",
                native_query_error(&error)
            )),
            error => syntax_error(QUERY_PARSE_ERROR_MSG, &error),
        })?;
    Ok(LuaQuery { inner: Arc::new(q) })
}

/// tree-sitter's own message for a query that does not compile.
fn native_query_error(error: &QueryError) -> String {
    let kind = match error.kind {
        QueryErrorKind::Field => "Invalid field name ",
        QueryErrorKind::NodeType => "Invalid node type ",
        QueryErrorKind::Capture => "Invalid capture name ",
        QueryErrorKind::Predicate => "Invalid predicate: ",
        QueryErrorKind::Structure => "Impossible pattern:\n",
        QueryErrorKind::Syntax => "Invalid syntax:\n",
        QueryErrorKind::Language => return error.message.clone(),
    };
    format!(
        "Query error at {}:{}. {kind}{}",
        error.row + 1,
        error.column + 1,
        error.message
    )
}

/// Looks up a named built-in query for {lang} (not yet implemented, always returns nil).
///
/// @param lang string Language name.
/// @param name string Query name, e.g. `"highlights"`.
/// @return (Query|nil) Query object, or nil if not found.
#[lua_fn]
fn get(_lua: &Lua, lang: String, name: String) -> mlua::Result<Option<LuaQuery>> {
    let _ = (lang, name);
    Ok(None)
}

lua_table! {
    /// Query compilation and lookup.
    ///
    /// Mirrors `vim.treesitter.query`. Use `parse()` to compile a tree-sitter
    /// query string into a `Query` object you can run against parsed trees.
    ///
    /// ```lua
    /// local q = caudra.treesitter.query.parse("lua", "(string) @str")
    /// ```
    "caudra.treesitter.query" => pub(crate) fn create_query_module(), DOCS [
        parse, get,
    ]
}

struct IterArgs {
    lua_node: LuaNode,
    source: String,
    start_row: Option<usize>,
    stop_row: Option<usize>,
}

impl IterArgs {
    fn parse(args: MultiValue, fn_name: &str) -> mlua::Result<Self> {
        let mut args_iter = args.into_iter();

        let node_ud = args_iter
            .next()
            .and_then(|v| v.as_userdata().cloned())
            .ok_or_else(|| mlua::Error::runtime(format!("{fn_name}: expected node as arg 1")))?;
        let lua_node = node_ud.borrow::<LuaNode>()?;

        let source = args_iter
            .next()
            .and_then(|v| match v {
                LuaValue::String(s) => s.to_str().ok().map(|s| s.to_owned()),
                _ => None,
            })
            .ok_or_else(|| mlua::Error::runtime(format!("{fn_name}: expected source as arg 2")))?;

        let start_row = args_iter.next().and_then(lua_to_usize);
        let stop_row = args_iter.next().and_then(lua_to_usize);

        Ok(Self {
            lua_node: lua_node.clone(),
            source,
            start_row,
            stop_row,
        })
    }
}

trait IterEntry: Send + Sync + 'static {
    fn to_lua_values(&self, lua: &mlua::Lua) -> mlua::Result<MultiValue>;
}

struct CaptureEntry {
    capture_index: u32,
    node: LuaNode,
    metadata: HashMap<String, String>,
}

impl IterEntry for CaptureEntry {
    fn to_lua_values(&self, lua: &mlua::Lua) -> mlua::Result<MultiValue> {
        let meta_table = lua.create_table()?;
        for (k, v) in &self.metadata {
            meta_table.set(k.as_str(), v.as_str())?;
        }
        Ok(MultiValue::from_iter([
            LuaValue::Integer((self.capture_index + 1) as i64),
            lua.pack(self.node.clone())?,
            LuaValue::Table(meta_table),
            LuaValue::Table(lua.create_table()?),
            LuaValue::Integer(1),
        ]))
    }
}

struct MatchEntry {
    pattern_index: usize,
    captures: HashMap<u32, Vec<LuaNode>>,
    metadata: HashMap<String, String>,
}

impl IterEntry for MatchEntry {
    fn to_lua_values(&self, lua: &mlua::Lua) -> mlua::Result<MultiValue> {
        let captures_table = lua.create_table()?;
        for (cap_idx, nodes) in &self.captures {
            let nodes_table = lua.create_table()?;
            for (j, n) in nodes.iter().enumerate() {
                nodes_table.raw_set(j + 1, n.clone())?;
            }
            captures_table.raw_set((*cap_idx as i64) + 1, nodes_table)?;
        }
        let meta_table = lua.create_table()?;
        for (k, v) in &self.metadata {
            meta_table.set(k.as_str(), v.as_str())?;
        }
        Ok(MultiValue::from_iter([
            LuaValue::Integer((self.pattern_index + 1) as i64),
            LuaValue::Table(captures_table),
            LuaValue::Table(meta_table),
            LuaValue::Integer(1),
        ]))
    }
}

fn stateful_iter<E: IterEntry>(lua: &mlua::Lua, results: Vec<E>) -> mlua::Result<mlua::Function> {
    let index = Arc::new(AtomicUsize::new(0));
    let results = Arc::new(results);
    lua.create_function(move |lua, ()| {
        let i = index.fetch_add(1, Ordering::Relaxed);
        if i >= results.len() {
            return Ok(MultiValue::new());
        }
        results[i].to_lua_values(lua)
    })
}

/// tree-sitter's `QueryCursor::set_point_range` from `start_row` to `stop_row`, which ignores a
/// range that starts after it ends and reads an end at row and column 0 as the end of the tree.
fn query_options(start_row: Option<usize>, stop_row: Option<usize>) -> QueryOptions {
    let point_range = start_row
        .map(|start| {
            let end = stop_row.filter(|&end| end > 0).unwrap_or(usize::MAX);
            Point::new(start, 0)..Point::new(end, 0)
        })
        .filter(|range| range.start <= range.end);
    QueryOptions {
        point_range,
        ..QueryOptions::default()
    }
}

fn collect_captures(query: &Query, args: &IterArgs) -> mlua::Result<Vec<CaptureEntry>> {
    let source_bytes = args.source.as_bytes();
    let document = &args.lua_node.tree;
    let mut regex_cache = HashMap::new();
    let mut results = Vec::new();

    let node = args.lua_node.ts_node()?;
    let options = query_options(args.start_row, args.stop_row);
    let captures = document
        .captures(query, node, &options)
        .map_err(|error| syntax_error(QUERY_FAILED_MSG, &error))?;
    for (m, capture_idx) in &captures {
        let mut metadata = HashMap::new();
        if !evaluate_predicates(
            query,
            m.pattern_index,
            m.captures(),
            source_bytes,
            &mut metadata,
            &mut regex_cache,
        ) {
            continue;
        }
        let Some(capture) = m.captures().get(*capture_idx) else {
            continue;
        };
        results.push(CaptureEntry {
            capture_index: capture.index,
            node: LuaNode::new(capture.node, Arc::clone(document)),
            metadata,
        });
    }
    Ok(results)
}

fn collect_matches(query: &Query, args: &IterArgs) -> mlua::Result<Vec<MatchEntry>> {
    let source_bytes = args.source.as_bytes();
    let document = &args.lua_node.tree;
    let mut regex_cache = HashMap::new();
    let mut results = Vec::new();

    let node = args.lua_node.ts_node()?;
    let options = query_options(args.start_row, args.stop_row);
    let matches = document
        .matches(query, node, &options)
        .map_err(|error| syntax_error(QUERY_FAILED_MSG, &error))?;
    for m in &matches {
        let mut metadata = HashMap::new();
        if !evaluate_predicates(
            query,
            m.pattern_index,
            m.captures(),
            source_bytes,
            &mut metadata,
            &mut regex_cache,
        ) {
            continue;
        }
        let mut captures_map: HashMap<u32, Vec<LuaNode>> = HashMap::new();
        for capture in m.captures() {
            captures_map
                .entry(capture.index)
                .or_default()
                .push(LuaNode::new(capture.node, Arc::clone(document)));
        }
        results.push(MatchEntry {
            pattern_index: m.pattern_index,
            captures: captures_map,
            metadata,
        });
    }
    Ok(results)
}

#[derive(Clone, Copy)]
struct PredicateModifiers {
    negated: bool,
    any: bool,
}

fn parse_predicate_op(op: &str) -> (PredicateModifiers, &str) {
    let (negated, rest) = op
        .strip_prefix("not-")
        .map(|r| (true, r))
        .unwrap_or((false, op));
    let (any, base) = rest
        .strip_prefix("any-")
        .map(|r| (true, r))
        .unwrap_or((false, rest));
    (PredicateModifiers { negated, any }, base)
}

fn evaluate_predicates(
    query: &Query,
    pattern_index: usize,
    captures: &[QueryCapture<'_>],
    source: &[u8],
    metadata: &mut HashMap<String, String>,
    regex_cache: &mut HashMap<String, Option<Regex>>,
) -> bool {
    for prop in query.property_settings(pattern_index) {
        if let Some(val) = &prop.value {
            metadata.insert(prop.key.to_string(), val.to_string());
        }
    }

    for predicate in query.general_predicates(pattern_index) {
        let (mods, base_op) = parse_predicate_op(predicate.operator.as_str());
        let args = &predicate.args;

        match base_op {
            "eq?" if eval_eq(captures, source, args, mods.any) == mods.negated => {
                return false;
            }
            "match?" | "lua-match?"
                if eval_match(captures, source, args, mods.any, regex_cache) == mods.negated =>
            {
                return false;
            }
            "contains?" if eval_contains(captures, source, args, mods.any) == mods.negated => {
                return false;
            }
            "any-of?" if eval_any_of(captures, source, args) == mods.negated => {
                return false;
            }
            "has-ancestor?" if eval_has_ancestor(captures, args) == mods.negated => {
                return false;
            }
            "has-parent?" if eval_has_parent(captures, args) == mods.negated => {
                return false;
            }
            "set!" => {
                eval_set(args, metadata);
            }
            _ => {}
        }
    }
    true
}

fn capture_text<'a>(captures: &[QueryCapture<'_>], source: &'a [u8], idx: u32) -> Option<&'a str> {
    captures
        .iter()
        .find(|c| c.index == idx)
        .and_then(|c| source.get(c.node.byte_range()))
        .and_then(|text| std::str::from_utf8(text).ok())
}

fn resolve_arg<'a>(
    captures: &[QueryCapture<'_>],
    source: &'a [u8],
    arg: &'a PredicateArg,
) -> Option<&'a str> {
    match arg {
        PredicateArg::Capture(idx) => capture_text(captures, source, *idx),
        PredicateArg::String(s) => Some(s.as_str()),
    }
}

fn eval_eq(captures: &[QueryCapture<'_>], source: &[u8], args: &[PredicateArg], any: bool) -> bool {
    let (Some(lhs), Some(rhs)) = (
        args.first().and_then(|a| resolve_arg(captures, source, a)),
        args.get(1).and_then(|a| resolve_arg(captures, source, a)),
    ) else {
        return false;
    };
    if any {
        lhs.lines().any(|line| line == rhs)
    } else {
        lhs == rhs
    }
}

fn eval_match(
    captures: &[QueryCapture<'_>],
    source: &[u8],
    args: &[PredicateArg],
    any: bool,
    regex_cache: &mut HashMap<String, Option<Regex>>,
) -> bool {
    let Some(text) = args.first().and_then(|a| resolve_arg(captures, source, a)) else {
        return false;
    };
    let Some(PredicateArg::String(pattern)) = args.get(1) else {
        return false;
    };
    let re = regex_cache.entry(pattern.to_string()).or_insert_with(|| {
        Regex::new(pattern.as_str())
            .inspect_err(|_| tracing::debug!(pattern = pattern.as_str(), "invalid regex predicate"))
            .ok()
    });
    let Some(re) = re else { return false };
    if any {
        text.lines().any(|line| re.is_match(line))
    } else {
        re.is_match(text)
    }
}

fn eval_contains(
    captures: &[QueryCapture<'_>],
    source: &[u8],
    args: &[PredicateArg],
    any: bool,
) -> bool {
    let Some(text) = args.first().and_then(|a| resolve_arg(captures, source, a)) else {
        return false;
    };
    let Some(needle) = args.get(1).and_then(|a| resolve_arg(captures, source, a)) else {
        return false;
    };
    if any {
        text.lines().any(|line| line.contains(needle))
    } else {
        text.contains(needle)
    }
}

fn eval_any_of(captures: &[QueryCapture<'_>], source: &[u8], args: &[PredicateArg]) -> bool {
    let Some(PredicateArg::Capture(idx)) = args.first() else {
        return false;
    };
    let Some(text) = capture_text(captures, source, *idx) else {
        return false;
    };
    args[1..].iter().any(|arg| match arg {
        PredicateArg::String(s) => text == s.as_str(),
        PredicateArg::Capture(idx) => {
            capture_text(captures, source, *idx).is_some_and(|t| t == text)
        }
    })
}

fn eval_has_ancestor(captures: &[QueryCapture<'_>], args: &[PredicateArg]) -> bool {
    let Some(PredicateArg::Capture(idx)) = args.first() else {
        return false;
    };
    let Some(PredicateArg::String(type_name)) = args.get(1) else {
        return false;
    };
    let Some(cap) = captures.iter().find(|c| c.index == *idx) else {
        return false;
    };
    let mut current = cap.node.parent();
    while let Some(parent) = current {
        if parent.kind() == type_name.as_str() {
            return true;
        }
        current = parent.parent();
    }
    false
}

fn eval_has_parent(captures: &[QueryCapture<'_>], args: &[PredicateArg]) -> bool {
    let Some(PredicateArg::Capture(idx)) = args.first() else {
        return false;
    };
    let Some(PredicateArg::String(type_name)) = args.get(1) else {
        return false;
    };
    let Some(cap) = captures.iter().find(|c| c.index == *idx) else {
        return false;
    };
    cap.node
        .parent()
        .is_some_and(|p| p.kind() == type_name.as_str())
}

fn eval_set(args: &[PredicateArg], metadata: &mut HashMap<String, String>) {
    let (Some(PredicateArg::String(key)), Some(PredicateArg::String(value))) =
        (args.first(), args.get(1))
    else {
        return;
    };
    metadata.insert(key.to_string(), value.to_string());
}

fn lua_to_usize(v: LuaValue) -> Option<usize> {
    match v {
        LuaValue::Integer(n) => Some(n as usize),
        LuaValue::Number(n) => Some(n as usize),
        _ => None,
    }
}
