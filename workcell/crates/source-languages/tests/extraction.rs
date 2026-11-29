//! The gate that a vendored query actually extracts something.
//!
//! A tags query compiling proves only that every node kind named in a pattern exists in the
//! grammar. It does not prove the pattern matches anything a real file contains, and a query that
//! compiles and captures nothing is the silent failure this suite exists to prevent: the map would
//! render, rank, and disclose no truncation while knowing nothing about that language.
//!
//! Each language owns one fixture under `tests/fixtures/`, named so `Language::from_path` resolves
//! it. The harness discovers them by that rule, so adding a language means adding a query and a
//! fixture, never editing this file.

use std::{collections::BTreeMap, path::Path};

use test_case::test_case;
use workcell_source_languages::{ALL, CaptureRole, Language, LanguageFamily, ReferenceKind};
use workcell_syntax_runtime::{
    Document, InputEdit, ParseOptions, Point, Query, QueryMatches, QueryOptions, SyntaxRuntime,
};

#[derive(Default)]
struct Captured {
    definitions: BTreeMap<String, usize>,
    references: BTreeMap<String, usize>,
    named_definitions: usize,
    named_references: usize,
    unnamed_definitions: usize,
}

fn fixture_for(language: Language) -> (std::path::PathBuf, String) {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let entries = std::fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()));
    let mut found = Vec::new();
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if Language::from_path(&path) == Some(language) {
            found.push(path);
        }
    }
    found.sort();
    assert_eq!(
        found.len(),
        1,
        "{} needs exactly one fixture in tests/fixtures, found {found:?}",
        language.name()
    );
    let path = found.remove(0);
    let source = std::fs::read_to_string(&path).expect("fixture is UTF-8");
    (path, source)
}

fn runtime() -> SyntaxRuntime {
    SyntaxRuntime::shared().expect("the syntax runtime starts")
}

fn tags_matches(language: Language, source: &str) -> (Query, QueryMatches) {
    let runtime = runtime();
    let query = language
        .tags_query(&runtime)
        .expect("the tags query compiles");
    let matches = runtime
        .parse_with_matches(
            source.as_bytes(),
            &ParseOptions::default(),
            &query,
            &QueryOptions::default(),
        )
        .expect("the source parses and the tags query runs");
    (query, matches)
}

fn document(language: Language, source: &str) -> Document {
    let runtime = runtime();
    let grammar = runtime.language(language.grammar()).expect("grammar loads");
    Document::parse(
        &runtime,
        &grammar,
        source.as_bytes(),
        &ParseOptions::default(),
    )
    .expect("the source parses")
}

fn sexp(document: &Document) -> String {
    document
        .to_sexp(document.root_node())
        .expect("the tree renders")
}

fn capture(language: Language, source: &str) -> Captured {
    let (query, matches) = tags_matches(language, source);
    let names = query.capture_names();
    let mut captured = Captured::default();
    for matched in matches.matches() {
        let mut anchor = None;
        let mut name = None;
        for entry in matched.captures() {
            let role = CaptureRole::classify(&names[entry.index as usize]);
            match role {
                CaptureRole::Definition(_) | CaptureRole::Reference(_) => anchor = Some(role),
                CaptureRole::Name => {
                    name = entry
                        .node
                        .utf8_text(source.as_bytes())
                        .ok()
                        .map(str::to_owned);
                }
                _ => {}
            }
        }
        match anchor {
            Some(CaptureRole::Definition(kind)) => match name {
                Some(name) => {
                    captured.named_definitions += 1;
                    *captured
                        .definitions
                        .entry(format!("{}:{name}", kind.name()))
                        .or_default() += 1;
                }
                None => captured.unnamed_definitions += 1,
            },
            Some(CaptureRole::Reference(kind)) => {
                if let Some(name) = name {
                    captured.named_references += 1;
                    *captured
                        .references
                        .entry(format!("{}:{name}", kind.name()))
                        .or_default() += 1;
                }
            }
            _ => {}
        }
    }
    captured
}

#[test]
fn every_language_extracts_definitions_from_its_fixture() {
    let mut empty = Vec::new();
    for &language in ALL {
        let (path, source) = fixture_for(language);
        let captured = capture(language, &source);
        if captured.named_definitions == 0 {
            empty.push(format!(
                "{} ({}) captured no named definition",
                language.name(),
                path.display()
            ));
        }
    }
    assert!(empty.is_empty(), "{}", empty.join("\n"));
}

#[test_case("<?php function run($object) { return clone($object, ['name' => value()]); }", "function:run", "call:value" ; "clone with arguments")]
#[test_case("<?php function run() { return apply(?, value()); }", "function:run", "call:apply" ; "partial application")]
#[test_case("<?php class Record { public function __construct(public private(set) string $name) { record($name); } }", "method:__construct", "call:record" ; "asymmetric constructor promotion")]
fn php_modern_syntax_preserves_named_definitions_and_calls(
    source: &str,
    definition: &str,
    reference: &str,
) {
    let parsed = document(Language::Php, source);
    assert!(!parsed.root_node().has_error(), "{}", sexp(&parsed));
    let captured = capture(Language::Php, source);
    assert_eq!(captured.definitions.get(definition), Some(&1));
    assert_eq!(captured.references.get(reference), Some(&1));
    assert_eq!(captured.unnamed_definitions, 0);
}

#[test]
fn php_heredoc_incremental_parsing_matches_a_fresh_parse() {
    const BEFORE: &str = "before";
    const AFTER: &str = "after!";
    const SOURCE: &str = "<?php\nfunction run() {\n    $text = <<<TEXT\nbefore\nTEXT;\n    return render($text);\n}\n";
    let mut incremental = document(Language::Php, SOURCE);
    assert!(!incremental.root_node().has_error());
    let start_byte = SOURCE.find(BEFORE).unwrap();
    let row = SOURCE[..start_byte]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count();
    let source = SOURCE.replace(BEFORE, AFTER);
    incremental
        .edit(
            &InputEdit {
                start_byte,
                old_end_byte: start_byte + BEFORE.len(),
                new_end_byte: start_byte + AFTER.len(),
                start_position: Point::new(row, 0),
                old_end_position: Point::new(row, BEFORE.len()),
                new_end_position: Point::new(row, AFTER.len()),
            },
            source.as_bytes(),
            &ParseOptions::default(),
        )
        .expect("the edit reparses");
    let fresh = document(Language::Php, &source);
    assert!(!incremental.root_node().has_error());
    assert_eq!(sexp(&incremental), sexp(&fresh));
    let captured = capture(Language::Php, &source);
    assert_eq!(captured.definitions.get("function:run"), Some(&1));
    assert_eq!(captured.references.get("call:render"), Some(&1));
}

#[test]
fn every_code_language_extracts_call_references() {
    // Config and prose lanes are data: they contribute sections and no call edges by design, so
    // only the code family is held to this. A code language with no call pattern would produce an
    // edgeless graph, which ranks every symbol identically and looks like a working map.
    let mut empty = Vec::new();
    for &language in ALL {
        if language.family() != LanguageFamily::Code {
            continue;
        }
        let (path, source) = fixture_for(language);
        let captured = capture(language, &source);
        let calls = captured
            .references
            .iter()
            .filter(|(key, _)| key.starts_with(ReferenceKind::Call.name()))
            .count();
        if calls == 0 {
            empty.push(format!(
                "{} ({}) captured no call reference",
                language.name(),
                path.display()
            ));
        }
    }
    assert!(empty.is_empty(), "{}", empty.join("\n"));
}

#[test]
fn config_and_prose_lanes_emit_no_call_references() {
    // The other half of the lane rule. A config key is not a call site, and an edge minted from one
    // would assert control flow that no execution performs.
    let mut offending = Vec::new();
    for &language in ALL {
        if language.family() == LanguageFamily::Code {
            continue;
        }
        let (path, source) = fixture_for(language);
        let captured = capture(language, &source);
        for key in captured.references.keys() {
            if key.starts_with(ReferenceKind::Call.name()) {
                offending.push(format!(
                    "{} ({}) emitted a call reference {key}",
                    language.name(),
                    path.display()
                ));
            }
        }
    }
    assert!(offending.is_empty(), "{}", offending.join("\n"));
}

#[test]
fn every_definition_carries_a_name() {
    // A definition capture without an accompanying `@name` cannot be addressed, ranked by name, or
    // resolved against, so it is a pattern bug rather than a partial result.
    let mut offending = Vec::new();
    for &language in ALL {
        let (path, source) = fixture_for(language);
        let captured = capture(language, &source);
        if captured.unnamed_definitions > 0 {
            offending.push(format!(
                "{} ({}) produced {} definition captures with no @name",
                language.name(),
                path.display(),
                captured.unnamed_definitions
            ));
        }
    }
    assert!(offending.is_empty(), "{}", offending.join("\n"));
}

#[test_case("#define LIMIT 4\n", "macro:LIMIT" ; "an object like macro")]
#[test_case("struct node { TAILQ_ENTRY(node) link; };\n", "field:link" ; "a field typed by a one argument macro")]
#[test_case("struct list { TAILQ_HEAD(head, node) first; };\n", "field:first" ; "a field typed by a two argument macro")]
#[test_case("void set_callback(item *i, int (*callback)(item *i));\n", "function:set_callback" ; "a prototype the grammar reads as a variable")]
fn a_c_header_parsed_as_cpp_keeps_its_definitions(source: &str, expected: &str) {
    // Every `.h` parses as C++, so the C++ query has to recover what the C grammar parses natively.
    let captured = capture(Language::Cpp, source);
    assert!(
        captured.definitions.contains_key(expected),
        "missing {expected}; captured {:?}",
        captured.definitions
    );
}

#[test_case("using TokenId = int;\n", "class:TokenId" ; "a type alias")]
#[test_case("template <typename T> using Rows = std::vector<T>;\n", "class:Rows" ; "an alias template")]
fn a_cpp_type_alias_is_a_type_definition(source: &str, expected: &str) {
    let captured = capture(Language::Cpp, source);
    assert!(
        captured.definitions.contains_key(expected),
        "missing {expected}; captured {:?}",
        captured.definitions
    );
}

#[test_case("__global__ void scale(float* data) {}\n", "function:scale" ; "a kernel")]
#[test_case("__device__ __forceinline__ float half_of(float v) { return v / 2; }\n", "function:half_of" ; "a device function")]
#[test_case("__constant__ float table[64];\n", "constant:table" ; "a constant memory table")]
#[test_case("void run(float* d) { scale<<<1, 32>>>(d); }\n", "call:scale" ; "a kernel launch")]
#[test_case("void run(float* d) { scale<32><<<1, 32>>>(d); }\n", "call:scale" ; "a templated kernel launch")]
fn cuda_parses_under_the_shared_cpp_query(source: &str, expected: &str) {
    let captured = capture(Language::Cuda, source);
    assert!(
        captured.definitions.contains_key(expected) || captured.references.contains_key(expected),
        "missing {expected}; captured {:?} and {:?}",
        captured.definitions,
        captured.references
    );
}

#[test_case("@interface Canvas : NSObject\n@end\n", "class:Canvas" ; "an interface")]
#[test_case("@implementation Canvas (Drawing)\n@end\n", "class:Canvas" ; "a category names the class it extends")]
#[test_case("@protocol Drawable\n- (void)draw;\n@end\n", "interface:Drawable" ; "a protocol")]
#[test_case("@protocol P\n- (id)initWithTitle:(id)t count:(int)c;\n@end\n", "method:initWithTitle" ; "a method named by its first keyword")]
#[test_case("@interface Canvas : NSObject\n@property NSString *title;\n@end\n", "field:title" ; "a property")]
#[test_case("static int clamp(int v) { return v; }\n", "function:clamp" ; "a c function")]
#[test_case("void f(id c) { [c drawInContext:nil]; }\n", "call:drawInContext" ; "a message send")]
#[test_case("@import CoreGraphics;\n", "import:CoreGraphics" ; "a module import")]
fn objc_captures_its_layer_on_top_of_c(source: &str, expected: &str) {
    let captured = capture(Language::ObjC, source);
    assert!(
        captured.definitions.contains_key(expected) || captured.references.contains_key(expected),
        "missing {expected}; captured {:?} and {:?}",
        captured.definitions,
        captured.references
    );
}

#[test]
fn objc_mints_one_call_reference_per_call_site() {
    // The C patterns already capture C calls, so a repeated pattern in the Objective-C layer would
    // double every edge, and a selector's later keywords are not separate methods.
    let captured = capture(
        Language::ObjC,
        "void f(id c) { clamp(1); [c initWithTitle:@\"a\" count:1]; }\n",
    );
    assert_eq!(captured.references.get("call:clamp"), Some(&1));
    assert_eq!(captured.references.get("call:initWithTitle"), Some(&1));
    assert_eq!(captured.references.get("call:count"), None);
}

#[test_case("function(canvas_add_test name)\nendfunction()\n", "function:canvas_add_test" ; "a function")]
#[test_case("macro(canvas_warn target)\nendmacro()\n", "macro:canvas_warn" ; "a macro")]
#[test_case("add_library(canvas STATIC a.c)\n", "function:canvas" ; "a library target")]
#[test_case("ADD_EXECUTABLE(canvas_cli main.c)\n", "function:canvas_cli" ; "a target command in upper case")]
#[test_case("option(CANVAS_TESTS \"Build the tests\" ON)\n", "constant:CANVAS_TESTS" ; "an option")]
#[test_case("set(CANVAS_SOURCES a.c)\n", "constant:CANVAS_SOURCES" ; "a variable")]
#[test_case("canvas_add_test(shape)\n", "call:canvas_add_test" ; "a command invocation")]
#[test_case("message(${CANVAS_SOURCES})\n", "read:CANVAS_SOURCES" ; "a variable read")]
#[test_case("find_package(Threads REQUIRED)\n", "import:Threads" ; "a package")]
#[test_case("Include(cmake/Warnings.cmake)\n", "import:cmake/Warnings.cmake" ; "a module included in mixed case")]
fn cmake_captures_commands_definitions_and_variables(source: &str, expected: &str) {
    let captured = capture(Language::CMake, source);
    assert!(
        captured.definitions.contains_key(expected) || captured.references.contains_key(expected),
        "missing {expected}; captured {:?} and {:?}",
        captured.definitions,
        captured.references
    );
}

#[test_case("add_executable(${name} main.c)\n" ; "a target")]
#[test_case("set(${prefix}_DIR x)\n" ; "a variable")]
#[test_case("function(${prefix}_run)\nendfunction()\n" ; "a function")]
#[test_case("include(${dir}/x.cmake)\ninclude(\"x.cmake\")\n" ; "an import")]
fn cmake_names_nothing_after_an_expansion_or_a_quoted_argument(source: &str) {
    let captured = capture(Language::CMake, source);
    let imports: Vec<_> = captured
        .references
        .keys()
        .filter(|key| key.starts_with(ReferenceKind::Import.name()))
        .collect();
    assert!(
        captured.definitions.is_empty() && imports.is_empty(),
        "named {:?} and {imports:?}",
        captured.definitions
    );
}

#[test_case("message Canvas {}\n", "class:Canvas" ; "a message")]
#[test_case("message Canvas { message Layer {} }\n", "class:Layer" ; "a nested message")]
#[test_case("enum Unit { UNIT_PIXEL = 0; }\n", "class:Unit" ; "an enum")]
#[test_case("syntax = \"proto2\";\nmessage M { optional group Result = 1 { optional string url = 2; } }\n", "class:Result" ; "a group")]
#[test_case("service Canvases { rpc Get(GetRequest) returns (Canvas); }\n", "interface:Canvases" ; "a service")]
#[test_case("service Canvases { rpc Get(GetRequest) returns (Canvas); }\n", "method:Get" ; "an rpc")]
#[test_case("service Canvases { rpc Watch(Req) returns (stream Canvas); }\n", "read:Canvas" ; "a streamed response type")]
#[test_case("message M { Shape shape = 1; }\n", "read:Shape" ; "a field type")]
#[test_case("message M { map<string, Shape> shapes = 1; }\n", "read:Shape" ; "a map value type")]
#[test_case("message M { google.protobuf.Timestamp at = 1; }\n", "read:Timestamp" ; "a qualified type by its last component")]
fn protobuf_captures_types_services_and_type_references(source: &str, expected: &str) {
    let captured = capture(Language::Protobuf, source);
    assert!(
        captured.definitions.contains_key(expected) || captured.references.contains_key(expected),
        "missing {expected}; captured {:?} and {:?}",
        captured.definitions,
        captured.references
    );
}

#[test]
fn protobuf_reads_a_qualified_type_once() {
    let captured = capture(
        Language::Protobuf,
        "message M { google.protobuf.Timestamp at = 1; }\n",
    );
    assert_eq!(captured.named_references, 1, "{:?}", captured.references);
}

fn tla_module(body: &str) -> String {
    format!("---- MODULE Spec ----\n{body}\n====\n")
}

#[test_case("", "module:Spec" ; "a module")]
#[test_case("CONSTANTS Runs, Limit", "constant:Limit" ; "a constant")]
#[test_case("CONSTANT Default(_)", "constant:Default" ; "a constant operator")]
#[test_case("VARIABLES pc, count", "constant:count" ; "a variable")]
#[test_case("Init == pc = 0", "function:Init" ; "a zero arity operator")]
#[test_case("Go(r, to) == pc' = to", "function:Go" ; "an operator with parameters")]
#[test_case("double[n \\in Nat] == 2 * n", "function:double" ; "a function definition")]
#[test_case("LOCAL Helper == 1", "function:Helper" ; "a local operator")]
#[test_case("Counter == INSTANCE Counters", "module:Counter" ; "a named instance")]
#[test_case("THEOREM Safety == TRUE", "constant:Safety" ; "a theorem")]
#[test_case("ASSUME Positive == 1 > 0", "constant:Positive" ; "an assumption")]
#[test_case("(* --algorithm Transfer\nbegin\n  Step: skip;\nend algorithm; *)", "module:Transfer" ; "a pluscal algorithm")]
#[test_case("(* --algorithm A\nprocedure Add(n) begin\n  L: return;\nend procedure;\nbegin\n  M: skip;\nend algorithm; *)", "function:Add" ; "a pluscal procedure")]
#[test_case("(* --algorithm A\nprocess Worker \\in {1}\nbegin\n  L: skip;\nend process;\nend algorithm; *)", "class:Worker" ; "a pluscal process")]
fn tla_captures_modules_declarations_definitions_and_facts(body: &str, expected: &str) {
    let captured = capture(Language::TlaPlus, &tla_module(body));
    assert!(
        captured.definitions.contains_key(expected),
        "missing {expected}; captured {:?}",
        captured.definitions
    );
}

#[test_case("Next == Edit \\/ Note", "call:Edit" ; "a zero arity operator")]
#[test_case("Next == \\E r \\in Runs : Start(r)", "call:Start" ; "an operator application")]
#[test_case("Next == pc' = 1", "call:pc" ; "a primed variable")]
#[test_case("Spec == Init /\\ [][Next]_vars", "call:Next" ; "an action in a box")]
#[test_case("Next == Counter!Step", "call:Step" ; "an instanced operator")]
#[test_case("EXTENDS Naturals, TLC", "import:TLC" ; "an extended module")]
#[test_case("INSTANCE Counters WITH n <- 1", "import:Counters" ; "an instanced module")]
fn tla_captures_every_name_in_expression_position(body: &str, expected: &str) {
    let captured = capture(Language::TlaPlus, &tla_module(body));
    assert!(
        captured.references.contains_key(expected),
        "missing {expected}; captured {:?}",
        captured.references
    );
}

#[test]
fn tla_let_definitions_are_not_symbols() {
    let captured = capture(
        Language::TlaPlus,
        &tla_module("Bump == LET Clamp(x) == x IN Clamp(1)"),
    );
    assert_eq!(captured.definitions.get("function:Clamp"), None);
    assert_eq!(captured.references.get("call:Clamp"), Some(&1));
}

#[test]
fn tla_module_names_are_imports_and_never_calls() {
    let captured = capture(
        Language::TlaPlus,
        &tla_module("EXTENDS Naturals\nINSTANCE Counters WITH n <- count"),
    );
    assert_eq!(captured.references.get("call:Naturals"), None);
    assert_eq!(captured.references.get("call:Counters"), None);
    assert_eq!(captured.references.get("call:count"), Some(&1));
}

#[test_case("= Intro <intro>\n", "section:= Intro" ; "a heading")]
#[test_case("#block[== Inner]\n", "section:== Inner" ; "a heading in a content block")]
#[test_case("#let note(body) = box(body)\n", "function:note" ; "a function")]
#[test_case("#let shout = word => upper(word)\n", "function:shout" ; "a closure binding")]
#[test_case("#let accent = rgb(\"#1f6feb\")\n", "constant:accent" ; "a constant")]
#[test_case("#let pending\n", "constant:pending" ; "a binding without a value")]
#[test_case("#let (rows, gap: g, ..rest) = (1, gap: 2)\n", "constant:g" ; "a destructuring binding")]
#[test_case("#note[text]\n", "call:note" ; "a call with a content argument")]
#[test_case("#theme.title(\"x\")\n", "call:title" ; "a qualified call")]
#[test_case("#show: report.with(title: [A])\n", "call:report" ; "a partial application")]
#[test_case("#show: template\n", "call:template" ; "a show rule applying a function")]
#[test_case("$ area(r) = pi r^2 $\n", "call:area" ; "a call in math")]
#[test_case("#import \"m.typ\": a, b as c\n", "import:b" ; "a renamed import")]
#[test_case("#import \"m.typ\" as m: a.b\n", "import:b" ; "a nested import")]
fn typst_captures_headings_bindings_calls_and_imports(source: &str, expected: &str) {
    let captured = capture(Language::Typst, source);
    assert!(
        captured.definitions.contains_key(expected) || captured.references.contains_key(expected),
        "missing {expected}; captured {:?} and {:?}",
        captured.definitions,
        captured.references
    );
}

#[test]
fn typst_records_only_what_a_file_exports() {
    let captured = capture(
        Language::Typst,
        "#import \"m.typ\" as m: a\n#let f(x) = {\n  let local = 1\n  x.with(local)\n}\n#let g = x => x\n#{ let block = 1 }\n",
    );
    assert_eq!(captured.definitions.get("function:f"), Some(&1));
    assert_eq!(captured.definitions.get("function:g"), Some(&1));
    assert_eq!(captured.definitions.get("constant:g"), None);
    assert_eq!(captured.definitions.get("constant:local"), None);
    assert_eq!(captured.definitions.get("constant:block"), None);
    assert_eq!(captured.references.get("call:with"), None);
    assert_eq!(captured.references.get("import:m"), None);
    assert_eq!(captured.references.get("import:a"), Some(&1));
}

#[test_case("<?xml version=\"1.0\"?>\n<project/>\n", &["section:project"] ; "an empty root")]
#[test_case("<project><build/></project>\n", &["section:build", "section:project"] ; "an empty child")]
#[test_case("<project><build><plugins><plugin/></plugins></build></project>\n", &["section:build", "section:project"] ; "nothing below the root's children")]
fn xml_sections_are_the_root_and_its_children(source: &str, expected: &[&str]) {
    let captured = capture(Language::Xml, source);
    let sections: Vec<_> = captured.definitions.keys().map(String::as_str).collect();
    assert_eq!(sections, expected);
}

#[test_case("struct Widget { Widget(int, char) stray; };\n", "field:stray" ; "a constructor followed by a stray token")]
#[test_case("void set_callback(item *i, int (*callback)(item *i));\n", "constant:set_callback" ; "a prototype the grammar reads as a variable")]
fn cpp_header_recovery_mints_no_false_definition(source: &str, unexpected: &str) {
    let captured = capture(Language::Cpp, source);
    assert!(
        !captured.definitions.contains_key(unexpected),
        "minted {unexpected}; captured {:?}",
        captured.definitions
    );
}

#[test_case("type Alias = Target" ; "named_type")]
#[test_case("type Alias = pkg.Target" ; "qualified_type")]
#[test_case("type Alias = func(int) int" ; "function_type")]
#[test_case("type Alias = struct { Value int }" ; "struct_type")]
#[test_case("type Alias = interface { Run() }" ; "interface_type")]
fn go_aliases_keep_the_existing_type_vocabulary_without_referencing_the_target(declaration: &str) {
    let captured = capture(Language::Go, &format!("package example\n{declaration}\n"));
    assert_eq!(captured.definitions.get("class:Alias"), Some(&1));
    assert!(!captured.definitions.contains_key("function:Alias"));
    assert!(!captured.definitions.contains_key("class:Target"));
    assert_eq!(captured.named_references, 0);
    assert_eq!(captured.unnamed_definitions, 0);
}

#[test]
fn go_aliases_do_not_widen_ambiguous_index_calls() {
    let captured = capture(
        Language::Go,
        "package example\ntype Alias = func(int)\nfunc run(fs []Alias, i int) { fs[i](3) }\n",
    );
    assert_eq!(captured.definitions.get("class:Alias"), Some(&1));
    assert!(!captured.references.contains_key("call:fs"));
    assert!(!captured.references.contains_key("call:Alias"));
}

#[test]
fn rust_captures_the_exact_shape_the_span_fix_depends_on() {
    // Ripwire's most expensive query bug: `@definition.method` captured on the `declaration_list`
    // wrapper, which has no `body:` field, so span widening climbed to the whole `impl` block and
    // every method inherited it. Enclosing attribution then resolved every call in the block to one
    // arbitrary method, which is how `Self::helper()` inside `bump` became `helper` calling itself.
    // The discriminator is the pattern shape, so the capture belongs on the `function_item`.
    let source = r"
pub struct Widget { pub count: u32 }
impl Widget {
    pub fn bump(&mut self) -> u32 { Self::helper(self.count) }
    fn helper(value: u32) -> u32 { value + 1 }
}
";
    let captured = capture(Language::Rust, source);
    assert_eq!(captured.definitions.get("method:bump"), Some(&1));
    assert_eq!(captured.definitions.get("method:helper"), Some(&1));
    assert_eq!(captured.definitions.get("class:Widget"), Some(&1));
    assert_eq!(captured.references.get("call:helper"), Some(&1));

    // The span the method capture reports must be the function, not the enclosing block.
    let (query, matches) = tags_matches(Language::Rust, source);
    let names = query.capture_names();
    let mut method_spans = Vec::new();
    for matched in matches.matches() {
        for entry in matched.captures() {
            if names[entry.index as usize] == "definition.method" {
                method_spans.push(
                    entry
                        .node
                        .utf8_text(source.as_bytes())
                        .expect("utf8")
                        .to_owned(),
                );
            }
        }
    }
    assert_eq!(method_spans.len(), 2);
    for span in &method_spans {
        assert!(
            span.starts_with("pub fn bump") || span.starts_with("fn helper"),
            "method span widened past the function: {span:?}"
        );
        assert!(
            !span.contains("impl Widget"),
            "method span swallowed the impl block: {span:?}"
        );
    }
}

#[test_case("use std::collections::HashMap;\n", "import:HashMap" ; "a path")]
#[test_case("use std::io::Error as IoError;\n", "import:IoError" ; "an alias")]
#[test_case("use std::collections::{HashMap, btree_map::Entry};\n", "import:Entry" ; "a brace group")]
#[test_case("use std::{fmt, io::Write as _W};\n", "import:_W" ; "an alias in a brace group")]
fn rust_captures_each_name_a_use_binds(source: &str, expected: &str) {
    let captured = capture(Language::Rust, source);
    assert!(
        captured.references.contains_key(expected),
        "missing {expected}; captured {:?}",
        captured.references
    );
}

#[test]
fn a_free_function_in_an_inline_rust_module_is_not_a_method() {
    let captured = capture(
        Language::Rust,
        "mod tests { fn helper() {} }\nimpl W { fn bump() {} }\n",
    );
    assert_eq!(captured.definitions.get("method:helper"), None);
    assert_eq!(captured.definitions.get("method:bump"), Some(&1));
}

#[test]
fn rust_captures_qualified_and_turbofish_calls() {
    // The dominant Rust call form is a `::` path. Upstream tree-sitter-rust's tags query has no
    // pattern for it, so a stock query is blind to most of a Rust codebase's call graph.
    let source = r"
fn caller() {
    Widget::new();
    util::deep::deepfn();
    Self::helper();
    Vec::<u32>::new();
    generic::<u32>(1);
    plain();
    make_it!();
}
";
    let captured = capture(Language::Rust, source);
    for expected in [
        "call:new",
        "call:deepfn",
        "call:helper",
        "call:generic",
        "call:plain",
        "call:make_it",
    ] {
        assert!(
            captured.references.contains_key(expected),
            "missing {expected}; captured {:?}",
            captured.references
        );
    }
}
