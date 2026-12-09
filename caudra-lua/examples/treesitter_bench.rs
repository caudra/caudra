//! Times what a Lua plugin does with `caudra.treesitter`: parse a file, iterate the captures of a
//! highlights-like query, and walk every node through `child` and `next_sibling`.
//!
//! `cargo run --release -p caudra-lua --example treesitter_bench -- <rounds> <file>...`
//! takes the language from each file's extension (`rs`, `py`, `lua`) and prints p50 and p95 per
//! operation in milliseconds, with the capture and node counts.

#[cfg(all(caudra_dev_dylib, debug_assertions))]
extern crate dev_dylib;

use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use caudra_agent::tools::ToolRegistry;
use caudra_lua::PluginHost;

const WARMUP_ROUNDS: usize = 3;
const RESULT_MARKER: &str = "BENCH_RESULT";

const RUST_QUERY: &str = r#"
(identifier) @variable
((identifier) @constant (#match? @constant "^[A-Z][A-Z0-9_]+$"))
((identifier) @variable.builtin (#eq? @variable.builtin "self"))
(type_identifier) @type
(primitive_type) @type.builtin
(field_identifier) @property
(function_item name: (identifier) @function)
(call_expression function: (identifier) @function.call)
(call_expression function: (field_expression field: (field_identifier) @function.method))
(macro_invocation macro: (identifier) @function.macro)
((scoped_identifier path: (identifier) @module) (#lua-match? @module "^[a-z_]+$"))
(string_literal) @string
(integer_literal) @number
(line_comment) @comment
["fn" "let" "pub" "impl" "struct" "enum" "use" "mod" "return" "if" "else" "for" "while" "match"] @keyword
"#;

const PYTHON_QUERY: &str = r#"
(identifier) @variable
((identifier) @constant (#match? @constant "^[A-Z][A-Z0-9_]*$"))
((identifier) @variable.builtin (#any-of? @variable.builtin "self" "cls"))
(function_definition name: (identifier) @function)
(class_definition name: (identifier) @type)
(call function: (identifier) @function.call)
(call function: (attribute attribute: (identifier) @function.method))
(attribute attribute: (identifier) @property)
((call function: (identifier) @function.builtin) (#any-of? @function.builtin "print" "len" "open"))
(string) @string
(integer) @number
(comment) @comment
["def" "class" "return" "if" "else" "elif" "for" "while" "import" "from" "with" "try" "except"] @keyword
"#;

const LUA_QUERY: &str = r#"
(identifier) @variable
((identifier) @constant (#lua-match? @constant "^[A-Z][A-Z_0-9]*$"))
((identifier) @variable.builtin (#eq? @variable.builtin "self"))
(function_declaration name: (identifier) @function)
(function_call name: (identifier) @function.call)
(function_call name: (dot_index_expression field: (identifier) @function.method))
(dot_index_expression field: (identifier) @property)
((function_call name: (identifier) @function.builtin) (#any-of? @function.builtin "assert" "print" "error"))
(string) @string
(number) @number
(comment) @comment
["local" "function" "return" "if" "then" "else" "end" "for" "while" "do" "in"] @keyword
"#;

fn language_for(path: &Path) -> Option<(&'static str, &'static str)> {
    match path.extension()?.to_str()? {
        "rs" => Some(("rust", RUST_QUERY)),
        "py" => Some(("python", PYTHON_QUERY)),
        "lua" => Some(("lua", LUA_QUERY)),
        _ => None,
    }
}

/// A Lua long bracket level whose closing bracket never appears in `text`.
fn long_bracket(text: &str) -> String {
    let mut level = String::from("=");
    while text.contains(&format!("]{level}]")) {
        level.push('=');
    }
    level
}

fn chunk(source: &str, lang: &str, query: &str, rounds: usize) -> String {
    let source_level = long_bracket(source);
    let query_level = long_bracket(query);
    format!(
        r#"
local source = [{source_level}[{source}]{source_level}]
local lang = "{lang}"
local query = caudra.treesitter.query.parse(lang, [{query_level}[{query}]{query_level}])
local function walk(node)
  local count = 1
  local _ = node:type()
  local child = node:child(0)
  while child do
    count = count + walk(child)
    child = child:next_sibling()
  end
  return count
end
local parse_ms, captures_ms, walk_ms = {{}}, {{}}, {{}}
local captures, nodes = 0, 0
for round = 1, {warmup} + {rounds} do
  local started = os.clock()
  local root = caudra.treesitter.get_parser(source, lang):parse()[1]:root()
  local parsed = os.clock()
  captures = 0
  for _ in query:iter_captures(root, source) do captures = captures + 1 end
  local captured = os.clock()
  nodes = walk(root)
  local walked = os.clock()
  if round > {warmup} then
    table.insert(parse_ms, (parsed - started) * 1000)
    table.insert(captures_ms, (captured - parsed) * 1000)
    table.insert(walk_ms, (walked - captured) * 1000)
  end
end
error("{RESULT_MARKER}|" .. captures .. "|" .. nodes .. "|" .. table.concat(parse_ms, ",")
  .. "|" .. table.concat(captures_ms, ",") .. "|" .. table.concat(walk_ms, ","))
"#,
        warmup = WARMUP_ROUNDS,
    )
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let rank = ((sorted.len() as f64 - 1.0) * fraction).round() as usize;
    sorted[rank]
}

fn summary(samples: &str) -> String {
    let mut values: Vec<f64> = samples
        .split(',')
        .filter_map(|value| value.parse().ok())
        .collect();
    values.sort_by(f64::total_cmp);
    format!(
        "p50 {:8.3} p95 {:8.3}",
        percentile(&values, 0.5),
        percentile(&values, 0.95)
    )
}

fn main() {
    let mut args = env::args().skip(1);
    let rounds: usize = args
        .next()
        .and_then(|rounds| rounds.parse().ok())
        .expect("usage: treesitter_bench <rounds> <file>...");
    let host = PluginHost::new(Arc::new(ToolRegistry::new())).expect("plugin host");
    for file in args {
        let path = Path::new(&file);
        let (lang, query) = language_for(path).expect("a .rs, .py or .lua file");
        let source = fs::read_to_string(path).expect("readable UTF-8 file");
        let error = host
            .load_source("treesitter_bench", &chunk(&source, lang, query, rounds))
            .expect_err("the bench chunk reports through an error");
        let message = error.to_string();
        let report = message
            .split_once(RESULT_MARKER)
            .unwrap_or_else(|| panic!("bench failed: {message}"))
            .1;
        let fields: Vec<&str> = report.split('|').collect();
        let [_, captures, nodes, parse, captured, walk, ..] = fields.as_slice() else {
            panic!("unexpected report: {report}");
        };
        let walk = walk.split_whitespace().next().unwrap_or_default();
        println!(
            "{file} ({lang}, {} lines): captures {captures} nodes {nodes}",
            source.lines().count()
        );
        println!("  parse    {}", summary(parse));
        println!("  captures {}", summary(captured));
        println!("  walk     {}", summary(walk));
    }
}
