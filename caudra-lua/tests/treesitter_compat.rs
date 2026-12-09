#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::sync::Arc;

use caudra_agent::tools::ToolRegistry;
use caudra_lua::PluginHost;

fn setup() -> (Arc<ToolRegistry>, PluginHost) {
    let reg = Arc::new(ToolRegistry::new());
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    (reg, host)
}

fn run_lua(host: &PluginHost, name: &str, src: &str) {
    host.load_source(name, src)
        .unwrap_or_else(|e| panic!("lua error in {name}: {e}"));
}

const RUST_SOURCE: &str = r#"
use std::sync::Arc;

const MAX_SIZE: usize = 1024;

pub struct Config {
    pub name: String,
    pub value: i32,
}

impl Config {
    pub fn new(name: String) -> Self {
        Self { name, value: 0 }
    }
}

fn helper(x: &str) -> bool {
    x.len() > MAX_SIZE
}
"#;

#[test]
fn parse_and_walk_nodes() {
    let (_reg, host) = setup();
    let src = format!(
        r#"
local source = [==[{RUST_SOURCE}]==]
local parser = caudra.treesitter.get_parser(source, "rust")
local trees = parser:parse()
local tree = trees[1]
local root = tree:root()

assert(root:type() == "source_file", "expected source_file, got " .. root:type())
assert(root:child_count() > 0)
assert(root:named_child_count() > 0)

local sp_row, sp_col, sp_byte = root:start()
assert(sp_row == 0, "start row should be 0")

local ep_row, ep_col, ep_byte = root:end_()
assert(ep_row > 0, "end row should be > 0")

assert(root:named() == true)
assert(root:has_error() == false)
assert(root:sexpr():sub(1, 12) == "(source_file")

local children = root:named_children()
assert(#children > 0, "should have named children")

local count = 0
local iter = root:iter_children()
while true do
    local child, field = iter()
    if child == nil then break end
    count = count + 1
end
assert(count == root:child_count(), "iter_children count mismatch")

local tree2 = root:tree()
local root2 = tree2:root()
assert(root:equal(root2), "root from tree() should equal original root")

local tree_copy = tree:copy()
local root_copy = tree_copy:root()
assert(root_copy:type() == "source_file")
"#
    );
    run_lua(&host, "parse_walk", &src);
}

#[test]
fn query_iter_captures() {
    let (_reg, host) = setup();
    let src = format!(
        r#"
local source = [==[{RUST_SOURCE}]==]
local parser = caudra.treesitter.get_parser(source, "rust")
local root = parser:parse()[1]:root()

local query = caudra.treesitter.query.parse("rust", [[
  (function_item name: (identifier) @fn_name)
  (struct_item name: (type_identifier) @struct_name)
]])

assert(#query.captures == 2)
assert(query.captures[1] == "fn_name")
assert(query.captures[2] == "struct_name")

local names = {{}}
for id, node, metadata in query:iter_captures(root, source) do
    local name = query.captures[id]
    local text = caudra.treesitter.get_node_text(node, source)
    names[name .. ":" .. text] = true
end

assert(names["fn_name:helper"], "did not find fn_name:helper")
assert(names["struct_name:Config"], "did not find struct_name:Config")
"#
    );
    run_lua(&host, "query_captures", &src);
}

#[test]
fn query_iter_matches() {
    let (_reg, host) = setup();
    let src = format!(
        r#"
local source = [==[{RUST_SOURCE}]==]
local parser = caudra.treesitter.get_parser(source, "rust")
local root = parser:parse()[1]:root()

local query = caudra.treesitter.query.parse("rust", [[
  (function_item
    name: (identifier) @fn_name
    parameters: (parameters) @fn_params)
]])

local match_count = 0
for pattern_idx, captures, metadata in query:iter_matches(root, source) do
    match_count = match_count + 1
    assert(type(pattern_idx) == "number")
    assert(type(captures) == "table")
end
assert(match_count > 0, "should find at least one match")
"#
    );
    run_lua(&host, "iter_matches", &src);
}

#[test]
fn node_navigation() {
    let (_reg, host) = setup();
    let src = format!(
        r#"
local source = [==[{RUST_SOURCE}]==]
local parser = caudra.treesitter.get_parser(source, "rust")
local root = parser:parse()[1]:root()

local first = root:child(0)
assert(first ~= nil)
assert(first:parent():equal(root), "parent should be root")

local second = first:next_sibling()
if second then
    assert(second:prev_sibling() ~= nil)
end

local first_named = root:named_child(0)
assert(first_named ~= nil)
local next_named = first_named:next_named_sibling()
if next_named then
    assert(next_named:named() == true)
end

local desc = root:descendant_for_range(0, 0, 0, 3)
assert(desc ~= nil)
local named_desc = root:named_descendant_for_range(0, 0, 0, 3)
assert(named_desc ~= nil)
assert(named_desc:named() == true)

local query = caudra.treesitter.query.parse("rust", "(function_item) @fn")
for _, node in query:iter_captures(root, source) do
    local name_nodes = node:field("name")
    assert(#name_nodes > 0, "function should have a name field")
    break
end

local id_query = caudra.treesitter.query.parse("rust", "(identifier) @id")
for _, node in id_query:iter_captures(root, source) do
    if node:parent() and node:parent():parent() then
        local child = root:child_with_descendant(node)
        assert(child ~= nil)
        assert(child:parent():equal(root), "result should be direct child of root")
        break
    end
end
"#
    );
    run_lua(&host, "node_navigation", &src);
}

#[test]
fn module_functions() {
    let (_reg, host) = setup();
    let src = format!(
        r#"
local source = [==[{RUST_SOURCE}]==]
local parser = caudra.treesitter.get_parser(source, "rust")
local root = parser:parse()[1]:root()

local sr, sc, er, ec = root:range()
assert(sr == 0 and sc == 0)
assert(er > 0)

local sr2, sc2, sb, er2, ec2, eb = root:range(true)
assert(sb == 0 and eb > 0)
assert(root:byte_length() == eb - sb)

local gnr_sr, gnr_sc, gnr_er, gnr_ec = caudra.treesitter.get_node_range(root)
assert(gnr_sr == sr and gnr_sc == sc)

local range6 = caudra.treesitter.get_range(root)
assert(range6[1] == sr and range6[3] == sb)

assert(caudra.treesitter.is_in_node_range(root, 1, 0) == true)

assert(caudra.treesitter.node_contains(root, {{1, 0, 2, 0}}) == true)

local child = root:named_child(0)
assert(child ~= nil)
assert(caudra.treesitter.is_ancestor(root, child) == true)
assert(caudra.treesitter.is_ancestor(child, root) == false)

local text = caudra.treesitter.get_node_text(child, source)
assert(type(text) == "string" and #text > 0)
"#
    );
    run_lua(&host, "module_functions", &src);
}

#[test]
fn language_tree_methods() {
    let (_reg, host) = setup();
    let src = format!(
        r#"
local source = [==[{RUST_SOURCE}]==]
local parser = caudra.treesitter.get_parser(source, "rust")

assert(parser:lang() == "rust")
assert(parser:source() == source)
assert(parser:is_valid() == true)

local children = parser:children()
assert(next(children) == nil, "children should be empty (no injections)")

assert(parser:contains({{0, 0, 1, 0}}) == true)

local regions = parser:included_regions()
assert(regions[1] ~= nil)

local trees = parser:parse()
assert(trees[1] ~= nil)

local trees_after = parser:trees()
assert(trees_after[1] ~= nil)

local tree_count = 0
parser:for_each_tree(function(tree, ltree)
    tree_count = tree_count + 1
    assert(tree:root():type() == "source_file")
end)
assert(tree_count == 1)

parser:destroy()
"#
    );
    run_lua(&host, "language_tree", &src);
}

#[test]
fn language_module() {
    let (_reg, host) = setup();
    run_lua(
        &host,
        "language_mod",
        r#"
caudra.treesitter.language.add("rust")

caudra.treesitter.language.register("rust", "rs")
assert(caudra.treesitter.language.get_lang("rs") == "rust")

caudra.treesitter.language.register("python", {"py", "pyi"})
assert(caudra.treesitter.language.get_lang("py") == "python")
assert(caudra.treesitter.language.get_lang("pyi") == "python")

local fts = caudra.treesitter.language.get_filetypes("python")
assert(#fts == 2, "expected 2 filetypes for python")

assert(caudra.treesitter.language.get_lang("unknown_ext_xyz") == nil)

local info = caudra.treesitter.language.inspect("rust")
assert(type(info.abi_version) == "number")
assert(#info.node_types > 0)
assert(#info.fields > 0)
"#,
    );
}

#[test]
fn python_parse_and_query() {
    let (_reg, host) = setup();
    run_lua(
        &host,
        "python_parse",
        r#"
local source = [[
def greet(name):
    return f"Hello, {name}!"

class Greeter:
    def __init__(self, prefix):
        self.prefix = prefix
]]

local parser = caudra.treesitter.get_parser(source, "python")
local root = parser:parse()[1]:root()
assert(root:type() == "module")

local query = caudra.treesitter.query.parse("python", [[
  (function_definition name: (identifier) @fn_name)
  (class_definition name: (identifier) @class_name)
]])

local names = {}
for id, node in query:iter_captures(root, source) do
    local name = query.captures[id]
    local text = caudra.treesitter.get_node_text(node, source)
    names[name .. ":" .. text] = true
end

assert(names["fn_name:greet"], "should find greet function")
assert(names["class_name:Greeter"], "should find Greeter class")
"#,
    );
}

#[test]
fn typescript_parse_and_query() {
    let (_reg, host) = setup();
    run_lua(
        &host,
        "typescript_parse",
        r#"
local source = [[
interface Config {
    name: string;
    value: number;
}

function processConfig(config: Config): string {
    return config.name;
}

export const DEFAULT: Config = { name: "default", value: 0 };
]]

local parser = caudra.treesitter.get_parser(source, "typescript")
local root = parser:parse()[1]:root()
assert(root:type() == "program")

local query = caudra.treesitter.query.parse("typescript", [[
  (interface_declaration name: (type_identifier) @iface_name)
  (function_declaration name: (identifier) @fn_name)
]])

local found = {}
for id, node in query:iter_captures(root, source) do
    local text = caudra.treesitter.get_node_text(node, source)
    found[query.captures[id] .. ":" .. text] = true
end

assert(found["iface_name:Config"], "should find Config interface")
assert(found["fn_name:processConfig"], "should find processConfig function")
"#,
    );
}

// The indexer aliases javascript onto the typescript grammar, so the javascript
// grammar is only reachable through an explicit get_parser call and nothing else
// in the suite would notice it regressing.
#[test]
fn javascript_parse_and_query() {
    let (_reg, host) = setup();
    run_lua(
        &host,
        "javascript_parse",
        r#"
local source = [[
import { readFile } from "node:fs/promises";

export class Greeter {
    constructor(prefix) {
        this.prefix = prefix;
    }

    async greet(name) {
        return `${this.prefix}, ${name}!`;
    }
}

export function processConfig(config) {
    return config.name;
}

const DEFAULT = { name: "default", value: 0 };
]]

local parser = caudra.treesitter.get_parser(source, "javascript")
local root = parser:parse()[1]:root()
assert(root:type() == "program")
assert(not root:has_error(), "javascript source should parse without errors")

local query = caudra.treesitter.query.parse("javascript", [[
  (class_declaration name: (identifier) @class_name)
  (function_declaration name: (identifier) @fn_name)
  (method_definition name: (property_identifier) @method_name)
]])

local found = {}
for id, node in query:iter_captures(root, source) do
    local text = caudra.treesitter.get_node_text(node, source)
    found[query.captures[id] .. ":" .. text] = true
end

assert(found["class_name:Greeter"], "should find Greeter class")
assert(found["fn_name:processConfig"], "should find processConfig function")
assert(found["method_name:greet"], "should find greet method")
"#,
    );
}

#[test]
fn predicates_filter_captures_and_directives_set_metadata() {
    const QUERY_ERROR: &str =
        r#"query parse error: Query error at 1:2. Invalid node type "not_a_node""#;
    let (_reg, host) = setup();
    run_lua(
        &host,
        "predicates",
        &format!(
            r#"
local source = "fn main() {{ let alpha = 1; let beta = alpha; }}\n"
local root = caudra.treesitter.get_parser(source, "rust"):parse()[1]:root()
local query = caudra.treesitter.query.parse("rust", [[
  ((identifier) @same (#eq? @same "alpha") (#set! kind "repeated"))
  ((identifier) @letter (#lua-match? @letter "^b"))
  ((identifier) @outer (#not-has-parent? @outer let_declaration))
]])

local seen = {{}}
for id, node, metadata in query:iter_captures(root, source) do
    local text = caudra.treesitter.get_node_text(node, source)
    table.insert(seen, query.captures[id] .. ":" .. text .. ":" .. (metadata.kind or ""))
end
local got = table.concat(seen, ",")
assert(got == "outer:main:,same:alpha:repeated,letter:beta:,same:alpha:repeated", got)

local ok, err = pcall(caudra.treesitter.query.parse, "rust", "(not_a_node) @x")
assert(not ok and string.find(tostring(err), [[{QUERY_ERROR}]], 1, true), tostring(err))
"#
        ),
    );
}

#[cfg(debug_assertions)]
#[test]
fn a_parse_that_traps_the_guest_is_a_lua_error_and_earlier_trees_still_answer() {
    use workcell_syntax_runtime::fault::{Fault, inject};

    const TRAP_MARKER: &str = "lua_treesitter_trap_marker";
    const TRAPPED_PARSE: &str = "failed to parse rust: the syntax guest trapped";
    const KEPT_SEXP: &str =
        "(source_file (function_item name: (identifier) parameters: (parameters) body: (block)))";
    inject(TRAP_MARKER, Fault::Every);
    let (_reg, host) = setup();
    run_lua(
        &host,
        "trapped_parse",
        &format!(
            r#"
local source = "fn kept() {{}}\n"
local root = caudra.treesitter.get_parser(source, "rust"):parse()[1]:root()
local query = caudra.treesitter.query.parse("rust", "(identifier) @id")

local trapping = caudra.treesitter.get_parser("fn {TRAP_MARKER}() {{}}\n", "rust")
local ok, err = pcall(function() return trapping:parse() end)
assert(not ok, "a trapped parse must not return a tree")
assert(string.find(tostring(err), "{TRAPPED_PARSE}", 1, true), tostring(err))

local names = {{}}
for _, node in query:iter_captures(root, source) do
    table.insert(names, caudra.treesitter.get_node_text(node, source))
end
assert(#names == 1 and names[1] == "kept", table.concat(names, ","))
assert(root:sexpr() == "{KEPT_SEXP}", root:sexpr())
"#
        ),
    );
}

#[test]
fn children_lists_every_child_and_extra_marks_comments() {
    let (_reg, host) = setup();
    run_lua(
        &host,
        "children_extra",
        r#"
local source = "fn helper() {}\n// trailing note\n"
local root = caudra.treesitter.get_parser(source, "rust"):parse()[1]:root()
local children = root:children()
assert(#children == root:child_count(), "children() must match child_count()")

local kinds = {}
for _, child in ipairs(children) do
    kinds[child:type()] = child:extra()
end
assert(kinds.function_item == false, "a function is not an extra node")
assert(kinds.line_comment == true, "a comment is an extra node")
"#,
    );
}
