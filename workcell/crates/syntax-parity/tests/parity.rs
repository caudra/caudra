//! Every grammar, parsed in the guest and natively over this repository's own files, must give the
//! same nodes, the same answers from every `Node`, `TreeCursor` and `Language` method, and the
//! same tags query matches and captures.

use std::collections::HashMap;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;

use test_case::test_case;
use tree_sitter::{Parser, Query, QueryCursor, StreamingIterator as _, Tree};
use workcell_source_languages::Language as SourceLanguage;
use workcell_syntax_parity::native;
use workcell_syntax_runtime::{
    Document, Grammar, InputEdit, Language, Node, ParseOptions, Point, QueryOptions, Range,
    SyntaxRuntime, SyntaxTree,
};

const FILES_PER_GRAMMAR: usize = 16;
const EDITED_FILES_PER_GRAMMAR: usize = 4;
const MAX_FILE_BYTES: usize = 32 * 1024;
const MAX_REPORTED: usize = 20;
const EDIT_INSERTION: &str = "(]{ x";
const REPOSITORY_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const ASTRO_EXTENSION: &str = "astro";
/// Lua's `variable_declaration` takes its `operator` field from the `assignment_statement` it
/// aliases, so native tree-sitter answers a grandchild for it.
const LUA_DECLARATION: &str = "local x = 1\n";
const LUA_FUNCTION: &str = "function f() return 1 end\n";
const LUA_OPERATOR_FIELD: &str = "operator";
const LUA_BODY_FIELD: &str = "body";
/// Grammars whose external scanner reads state it never initialized, so a tree with errors
/// depends on what the allocator handed out: zeroed memory in the guest, reused memory natively.
const UNINITIALIZED_SCANNER_STATE: &[Grammar] = &[Grammar::Cmake];
/// Grammars this repository has no file for, each with a sample.
const SAMPLES: &[(Grammar, &str)] = &[(
    Grammar::Astro,
    "---\nconst title = 'x';\n---\n<html><body><h1 class=\"a\">{title}</h1>\n<script>let a = 1;</script>\n<style>h1 { color: red; }</style></body></html>\n",
)];

/// The grammar this test parses a file with: JavaScript gets its own, which only the guest
/// carries besides TSX.
fn node_grammar(language: SourceLanguage) -> Grammar {
    match language {
        SourceLanguage::JavaScript => Grammar::JavaScript,
        other => other.grammar(),
    }
}

struct Sample {
    label: String,
    source: Vec<u8>,
    language: Option<SourceLanguage>,
}

fn repository_files() -> Vec<PathBuf> {
    let output = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(REPOSITORY_ROOT)
        .output()
        .expect("git ls-files runs");
    assert!(output.status.success(), "git ls-files failed");
    let mut files: Vec<PathBuf> = output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(String::from_utf8_lossy(path).into_owned()))
        .collect();
    files.sort();
    files
}

fn file_grammar(path: &Path) -> Option<(Grammar, Option<SourceLanguage>)> {
    if path
        .extension()
        .is_some_and(|extension| extension == ASTRO_EXTENSION)
    {
        return Some((Grammar::Astro, None));
    }
    let language = SourceLanguage::from_path(path)?;
    Some((node_grammar(language), Some(language)))
}

fn spread<T>(items: Vec<T>, count: usize) -> Vec<T> {
    let stride = items.len().div_ceil(count).max(1);
    items.into_iter().step_by(stride).collect()
}

fn read_sample(path: &Path, language: Option<SourceLanguage>) -> Option<Sample> {
    let mut source = std::fs::read(Path::new(REPOSITORY_ROOT).join(path)).ok()?;
    source.truncate(MAX_FILE_BYTES);
    Some(Sample {
        label: path.display().to_string(),
        source,
        language,
    })
}

/// The grammar's files and samples, each also cut in half so error recovery is covered too.
fn corpus(grammar: Grammar, files: &[PathBuf]) -> Vec<Sample> {
    let matching: Vec<(&PathBuf, Option<SourceLanguage>)> = files
        .iter()
        .filter_map(|path| {
            let (found, language) = file_grammar(path)?;
            (found == grammar).then_some((path, language))
        })
        .collect();
    let mut samples: Vec<Sample> = spread(matching, FILES_PER_GRAMMAR)
        .into_iter()
        .filter_map(|(path, language)| read_sample(path, language))
        .collect();
    samples.extend(
        SAMPLES
            .iter()
            .filter(|(sample_grammar, _)| *sample_grammar == grammar)
            .map(|(_, source)| Sample {
                label: format!("{} sample", grammar.name()),
                source: source.as_bytes().to_vec(),
                language: None,
            }),
    );
    let halves: Vec<Sample> = samples
        .iter()
        .map(|sample| Sample {
            label: format!("{} (first half)", sample.label),
            source: sample.source[..sample.source.len() / 2].to_vec(),
            language: sample.language,
        })
        .collect();
    samples.extend(halves);
    samples.push(Sample {
        label: "empty".to_owned(),
        source: Vec::new(),
        language: None,
    });
    samples
}

struct Report {
    label: String,
    found: Vec<String>,
    /// Empty-range searches where hidden nodes led native tree-sitter to another node at the
    /// position: the documented divergence of `Node::descendant_for_byte_range`.
    hidden: usize,
}

impl Report {
    fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            found: Vec::new(),
            hidden: 0,
        }
    }

    fn check<T: PartialEq + Debug>(&mut self, what: impl FnOnce() -> String, native: T, ours: T) {
        if native != ours && self.found.len() < MAX_REPORTED {
            self.found.push(format!(
                "{}: {}: native {native:?}, guest {ours:?}",
                self.label,
                what()
            ));
        }
    }
}

fn depends_on_allocator(grammar: Grammar, tree: &Tree) -> bool {
    UNINITIALIZED_SCANNER_STATE.contains(&grammar) && tree.root_node().has_error()
}

/// Tolerates only the divergence `Node::descendant_for_byte_range` documents: on an empty range,
/// native tree-sitter walks hidden nodes the table leaves out, so it can answer another node that
/// also touches the position.
fn check_descendant(
    report: &mut Report,
    what: impl FnOnce() -> String,
    native: Option<usize>,
    ours: Option<Node<'_>>,
    empty: bool,
    tree: &SyntaxTree,
    position: impl Fn(Node<'_>) -> bool,
) {
    let touches = native
        .and_then(|native| tree.node(native))
        .is_some_and(&position);
    if empty && touches && ours.is_some_and(&position) && native != ours.map(|node| node.id()) {
        report.hidden += 1;
        return;
    }
    report.check(what, native, ours.map(|node| node.id()));
}

fn point(native: tree_sitter::Point) -> Point {
    Point::new(native.row, native.column)
}

fn native_point(ours: Point) -> tree_sitter::Point {
    tree_sitter::Point::new(ours.row, ours.column)
}

/// Native nodes in pre-order, which is the order of the guest's table.
fn native_nodes(tree: &Tree) -> Vec<tree_sitter::Node<'_>> {
    let mut nodes = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        nodes.push(cursor.node());
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    nodes
}

struct Index(HashMap<usize, usize>);

impl Index {
    fn of(&self, node: Option<tree_sitter::Node<'_>>) -> Option<usize> {
        node.map(|node| self.0.get(&node.id()).copied().unwrap_or(usize::MAX))
    }
}

fn ours(node: Option<Node<'_>>) -> Option<usize> {
    node.map(|node| node.id())
}

fn compare_language(report: &mut Report, native: &tree_sitter::Language, ours: &Language) {
    report.check(
        || "abi_version".into(),
        native.abi_version(),
        ours.abi_version(),
    );
    report.check(
        || "node_kind_count".into(),
        native.node_kind_count(),
        ours.node_kind_count(),
    );
    report.check(
        || "field_count".into(),
        native.field_count(),
        ours.field_count(),
    );
    let kinds = u16::try_from(native.node_kind_count()).expect("kinds fit u16");
    for id in (0..kinds).chain([u16::MAX - 1, u16::MAX]) {
        let kind = native.node_kind_for_id(id);
        report.check(
            || format!("node_kind_for_id({id})"),
            kind,
            ours.node_kind_for_id(id),
        );
        report.check(
            || format!("node_kind_is_named({id})"),
            native.node_kind_is_named(id),
            ours.node_kind_is_named(id),
        );
        report.check(
            || format!("node_kind_is_visible({id})"),
            native.node_kind_is_visible(id),
            ours.node_kind_is_visible(id),
        );
        report.check(
            || format!("node_kind_is_supertype({id})"),
            native.node_kind_is_supertype(id),
            ours.node_kind_is_supertype(id),
        );
        if let Some(kind) = kind {
            for named in [true, false] {
                report.check(
                    || format!("id_for_node_kind({kind:?}, {named})"),
                    native.id_for_node_kind(kind, named),
                    ours.id_for_node_kind(kind, named),
                );
            }
        }
    }
    let fields = u16::try_from(native.field_count()).expect("fields fit u16");
    for id in 0..=fields + 1 {
        let name = native.field_name_for_id(id);
        report.check(
            || format!("field_name_for_id({id})"),
            name,
            ours.field_name_for_id(id),
        );
        if let Some(name) = name {
            report.check(
                || format!("field_id_for_name({name:?})"),
                native.field_id_for_name(name),
                ours.field_id_for_name(name),
            );
        }
    }
}

fn compare_trees(report: &mut Report, native: &Tree, tree: &SyntaxTree) {
    let nodes = native_nodes(native);
    report.check(|| "node count".into(), nodes.len(), tree.node_count());
    if nodes.len() != tree.node_count() {
        return;
    }
    let index = Index(
        nodes
            .iter()
            .enumerate()
            .map(|(position, node)| (node.id(), position))
            .collect(),
    );
    let fields = u16::try_from(native.language().field_count()).expect("fields fit u16");
    let native_root = native.root_node();
    let root = tree.root_node();
    for (position, &expected) in nodes.iter().enumerate() {
        let Some(node) = tree.node(position) else {
            report.check(|| format!("node {position}"), true, false);
            continue;
        };
        compare_node(report, &index, expected, node, fields);
        let at = || format!("node {position} ({})", expected.kind());
        let mut native_ancestor = Some(native_root);
        let mut ancestor = Some(root);
        while let (Some(native_above), Some(above)) = (native_ancestor, ancestor) {
            report.check(
                || format!("{} node {}.child_with_descendant", at(), above.id()),
                index.of(native_above.child_with_descendant(expected)),
                ours(above.child_with_descendant(node)),
            );
            native_ancestor = native_above.child_with_descendant(expected);
            ancestor = native_ancestor
                .and_then(|next| index.of(Some(next)))
                .and_then(|next| tree.node(next));
        }
        let (start, end) = (expected.start_byte(), expected.end_byte());
        for (from, to) in [(start, end), (start, start), (end, end)] {
            check_descendant(
                report,
                || format!("{} descendant_for_byte_range({from}, {to})", at()),
                index.of(native_root.descendant_for_byte_range(from, to)),
                root.descendant_for_byte_range(from, to),
                from == to,
                tree,
                |node| (node.start_byte()..=node.end_byte()).contains(&from),
            );
            check_descendant(
                report,
                || format!("{} named_descendant_for_byte_range({from}, {to})", at()),
                index.of(native_root.named_descendant_for_byte_range(from, to)),
                root.named_descendant_for_byte_range(from, to),
                from == to,
                tree,
                |node| (node.start_byte()..=node.end_byte()).contains(&from),
            );
        }
        let (start, end) = (expected.start_position(), expected.end_position());
        for (from, to) in [(start, end), (start, start)] {
            check_descendant(
                report,
                || format!("{} descendant_for_point_range({from}, {to})", at()),
                index.of(native_root.descendant_for_point_range(from, to)),
                root.descendant_for_point_range(point(from), point(to)),
                from == to,
                tree,
                |node| (node.start_position()..=node.end_position()).contains(&point(from)),
            );
            check_descendant(
                report,
                || format!("{} named_descendant_for_point_range({from}, {to})", at()),
                index.of(native_root.named_descendant_for_point_range(from, to)),
                root.named_descendant_for_point_range(point(from), point(to)),
                from == to,
                tree,
                |node| (node.start_position()..=node.end_position()).contains(&point(from)),
            );
        }
    }
    compare_cursor(report, &index, native_root, root);
    if let (Some(native_child), Some(child)) = (native_root.child(0), root.child(0)) {
        compare_cursor(report, &index, native_child, child);
    }
}

fn compare_node(
    report: &mut Report,
    index: &Index,
    native: tree_sitter::Node<'_>,
    node: Node<'_>,
    fields: u16,
) {
    let at = || format!("node {} ({})", node.id(), native.kind());
    macro_rules! same {
        ($($method:ident),+) => {
            $(report.check(|| format!("{} {}", at(), stringify!($method)), native.$method(), node.$method());)+
        };
    }
    same!(
        kind,
        kind_id,
        is_named,
        is_error,
        is_missing,
        is_extra,
        has_error,
        has_changes,
        start_byte,
        end_byte,
        byte_range,
        child_count,
        named_child_count,
        descendant_count
    );
    report.check(
        || format!("{} start_position", at()),
        point(native.start_position()),
        node.start_position(),
    );
    report.check(
        || format!("{} end_position", at()),
        point(native.end_position()),
        node.end_position(),
    );
    macro_rules! same_node {
        ($($method:ident),+) => {
            $(report.check(|| format!("{} {}", at(), stringify!($method)), index.of(native.$method()), ours(node.$method()));)+
        };
    }
    same_node!(
        parent,
        next_sibling,
        prev_sibling,
        next_named_sibling,
        prev_named_sibling
    );
    for child in 0..=native.child_count() {
        report.check(
            || format!("{} child({child})", at()),
            index.of(native.child(child)),
            ours(node.child(child)),
        );
        report.check(
            || format!("{} field_name_for_child({child})", at()),
            native.field_name_for_child(child),
            node.field_name_for_child(child),
        );
    }
    let named = u32::try_from(native.named_child_count()).expect("children fit u32");
    for child in 0..=named {
        report.check(
            || format!("{} named_child({child})", at()),
            index.of(native.named_child(child)),
            ours(node.named_child(child)),
        );
    }
    let mut native_cursor = native.walk();
    let mut cursor = node.walk();
    report.check(
        || format!("{} children", at()),
        native
            .children(&mut native_cursor)
            .map(|child| index.of(Some(child)))
            .collect::<Vec<_>>(),
        node.children(&mut cursor)
            .map(|child| Some(child.id()))
            .collect(),
    );
    report.check(
        || format!("{} named_children", at()),
        native
            .named_children(&mut native_cursor)
            .map(|child| index.of(Some(child)))
            .collect::<Vec<_>>(),
        node.named_children(&mut cursor)
            .map(|child| Some(child.id()))
            .collect(),
    );
    if native.child_count() == 0 {
        return;
    }
    for field in 1..=fields {
        report.check(
            || format!("{} child_by_field_id({field})", at()),
            index.of(native.child_by_field_id(field)),
            ours(node.child_by_field_id(field)),
        );
        let field = field.try_into().expect("field ids from 1 are nonzero");
        report.check(
            || format!("{} children_by_field_id({field})", at()),
            native
                .children_by_field_id(field, &mut native_cursor)
                .map(|child| index.of(Some(child)))
                .collect::<Vec<_>>(),
            node.children_by_field_id(field, &mut cursor)
                .map(|child| Some(child.id()))
                .collect(),
        );
    }
    if let Some(name) =
        (0..native.child_count()).find_map(|child| native.field_name_for_child(child))
    {
        report.check(
            || format!("{} child_by_field_name({name})", at()),
            index.of(native.child_by_field_name(name)),
            ours(node.child_by_field_name(name)),
        );
        report.check(
            || format!("{} children_by_field_name({name})", at()),
            native
                .children_by_field_name(name, &mut native_cursor)
                .map(|child| index.of(Some(child)))
                .collect::<Vec<_>>(),
            node.children_by_field_name(name, &mut cursor)
                .map(|child| Some(child.id()))
                .collect(),
        );
    }
}

/// Walks both cursors through every node below `native` and `node` with the same moves.
fn compare_cursor(
    report: &mut Report,
    index: &Index,
    native: tree_sitter::Node<'_>,
    node: Node<'_>,
) {
    let mut expected = native.walk();
    let mut cursor = node.walk();
    let mut step = 0_usize;
    let mut compare = |report: &mut Report,
                       expected: &tree_sitter::TreeCursor<'_>,
                       cursor: &workcell_syntax_runtime::TreeCursor<'_>| {
        step += 1;
        let at = step;
        report.check(
            || format!("cursor step {at} node"),
            index.of(Some(expected.node())),
            Some(cursor.node().id()),
        );
        report.check(
            || format!("cursor step {at} field_id"),
            expected.field_id(),
            cursor.field_id(),
        );
        report.check(
            || format!("cursor step {at} field_name"),
            expected.field_name(),
            cursor.field_name(),
        );
        report.check(
            || format!("cursor step {at} depth"),
            expected.depth(),
            cursor.depth(),
        );
    };
    compare(report, &expected, &cursor);
    loop {
        let descended = expected.goto_first_child();
        report.check(
            || "cursor goto_first_child".into(),
            descended,
            cursor.goto_first_child(),
        );
        if descended {
            compare(report, &expected, &cursor);
            continue;
        }
        loop {
            let moved = expected.goto_next_sibling();
            report.check(
                || "cursor goto_next_sibling".into(),
                moved,
                cursor.goto_next_sibling(),
            );
            if moved {
                compare(report, &expected, &cursor);
                break;
            }
            let climbed = expected.goto_parent();
            report.check(
                || "cursor goto_parent".into(),
                climbed,
                cursor.goto_parent(),
            );
            if !climbed {
                return;
            }
            compare(report, &expected, &cursor);
        }
    }
}

fn native_parse(grammar: Grammar, source: &[u8], ranges: &[Range]) -> Tree {
    let mut parser = Parser::new();
    parser
        .set_language(&native(grammar))
        .expect("grammar loads");
    let ranges: Vec<tree_sitter::Range> = ranges
        .iter()
        .map(|range| tree_sitter::Range {
            start_byte: range.start_byte,
            end_byte: range.end_byte,
            start_point: native_point(range.start_point),
            end_point: native_point(range.end_point),
        })
        .collect();
    parser
        .set_included_ranges(&ranges)
        .expect("ranges are ordered");
    parser.parse(source, None).expect("native parse succeeds")
}

fn position(source: &[u8], byte: usize) -> Point {
    let before = &source[..byte];
    let row = before.iter().filter(|&&byte| byte == b'\n').count();
    let line_start = before
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |newline| newline + 1);
    Point::new(row, byte - line_start)
}

fn char_boundary(source: &[u8], mut byte: usize) -> usize {
    while byte < source.len() && (source[byte] & 0xC0) == 0x80 {
        byte += 1;
    }
    byte
}

/// The middle half of the source's lines, as one included range.
fn middle_range(source: &[u8]) -> Range {
    let lines: Vec<usize> = std::iter::once(0)
        .chain(
            source
                .iter()
                .enumerate()
                .filter(|(_, byte)| **byte == b'\n')
                .map(|(at, _)| at + 1),
        )
        .filter(|&start| start <= source.len())
        .collect();
    let start_byte = lines[lines.len() / 4];
    let end_byte = lines[lines.len() * 3 / 4].max(start_byte);
    Range {
        start_byte,
        end_byte,
        start_point: position(source, start_byte),
        end_point: position(source, end_byte),
    }
}

/// Replaces a span in the middle of `source`, as an editor would.
fn edit_of(source: &[u8]) -> (InputEdit, Vec<u8>) {
    let start = char_boundary(source, source.len() / 2);
    let old_end = char_boundary(source, (start + source.len() / 16).min(source.len()));
    let mut edited = source[..start].to_vec();
    edited.extend_from_slice(EDIT_INSERTION.as_bytes());
    edited.extend_from_slice(&source[old_end..]);
    let new_end = start + EDIT_INSERTION.len();
    let edit = InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: position(source, start),
        old_end_position: position(source, old_end),
        new_end_position: position(&edited, new_end),
    };
    (edit, edited)
}

fn native_edit(edit: &InputEdit) -> tree_sitter::InputEdit {
    tree_sitter::InputEdit {
        start_byte: edit.start_byte,
        old_end_byte: edit.old_end_byte,
        new_end_byte: edit.new_end_byte,
        start_position: native_point(edit.start_position),
        old_end_position: native_point(edit.old_end_position),
        new_end_position: native_point(edit.new_end_position),
    }
}

type MatchRow = (usize, u32, Vec<(u32, Option<usize>)>);

fn compare_tags(
    report: &mut Report,
    runtime: &SyntaxRuntime,
    language: SourceLanguage,
    sample: &Sample,
    native: &Tree,
    document: &Document,
) {
    let native_query = &Query::new(
        &workcell_syntax_parity::native(language.grammar()),
        language.tags_source(),
    )
    .expect("the tags query compiles natively");
    let query = runtime
        .query(document.tree().grammar(), language.tags_source())
        .expect("the tags query compiles in the guest");
    report.check(
        || "capture names".into(),
        native_query.capture_names().to_vec(),
        query.capture_names().iter().map(String::as_str).collect(),
    );
    report.check(
        || "pattern count".into(),
        native_query.pattern_count(),
        query.pattern_count(),
    );
    let nodes = native_nodes(native);
    let index = Index(
        nodes
            .iter()
            .enumerate()
            .map(|(position, node)| (node.id(), position))
            .collect(),
    );
    let source = sample.source.as_slice();
    let middle = source.len() / 3..source.len() * 2 / 3;
    for byte_range in [None, Some(middle)] {
        let mut cursor = QueryCursor::new();
        if let Some(range) = &byte_range {
            cursor.set_byte_range(range.clone());
        }
        let mut expected = Vec::<MatchRow>::new();
        let mut matches = cursor.matches(native_query, native.root_node(), source);
        while let Some(matched) = matches.next() {
            expected.push((
                matched.pattern_index,
                matched.id(),
                matched
                    .captures()
                    .iter()
                    .map(|capture| (capture.index, index.of(Some(capture.node))))
                    .collect(),
            ));
        }
        let options = QueryOptions {
            byte_range: byte_range.clone(),
            ..QueryOptions::default()
        };
        let found: Vec<MatchRow> = document
            .matches(&query, document.root_node(), &options)
            .expect("the guest runs the tags query")
            .iter()
            .map(|matched| {
                (
                    matched.pattern_index,
                    matched.id(),
                    matched
                        .captures()
                        .iter()
                        .map(|capture| (capture.index, Some(capture.node.id())))
                        .collect(),
                )
            })
            .collect();
        report.check(
            || format!("tags matches over {byte_range:?}"),
            expected,
            found,
        );
        let mut expected = Vec::<(MatchRow, usize)>::new();
        let mut captures = cursor.captures(native_query, native.root_node(), source);
        while let Some((matched, capture)) = captures.next() {
            expected.push((
                (
                    matched.pattern_index,
                    matched.id(),
                    matched
                        .captures()
                        .iter()
                        .map(|capture| (capture.index, index.of(Some(capture.node))))
                        .collect(),
                ),
                *capture,
            ));
        }
        let found: Vec<(MatchRow, usize)> = document
            .captures(&query, document.root_node(), &options)
            .expect("the guest runs the tags query")
            .iter()
            .map(|(matched, capture)| {
                (
                    (
                        matched.pattern_index,
                        matched.id(),
                        matched
                            .captures()
                            .iter()
                            .map(|capture| (capture.index, Some(capture.node.id())))
                            .collect(),
                    ),
                    *capture,
                )
            })
            .collect();
        report.check(
            || format!("tags captures over {byte_range:?}"),
            expected,
            found,
        );
    }
    let one_shot = runtime
        .parse_with_matches(
            source,
            &ParseOptions::default(),
            &query,
            &QueryOptions::default(),
        )
        .expect("the guest parses and queries in one call");
    report.check(
        || "parse_with_matches count".into(),
        document
            .matches(&query, document.root_node(), &QueryOptions::default())
            .map(|matches| matches.len())
            .ok(),
        Some(one_shot.matches().len()),
    );
}

#[test_case(Grammar::Astro ; "astro")]
#[test_case(Grammar::Bash ; "bash")]
#[test_case(Grammar::C ; "c")]
#[test_case(Grammar::CSharp ; "c_sharp")]
#[test_case(Grammar::Cmake ; "cmake")]
#[test_case(Grammar::Containerfile ; "containerfile")]
#[test_case(Grammar::Cpp ; "cpp")]
#[test_case(Grammar::Css ; "css")]
#[test_case(Grammar::Cuda ; "cuda")]
#[test_case(Grammar::Dart ; "dart")]
#[test_case(Grammar::Elixir ; "elixir")]
#[test_case(Grammar::Gleam ; "gleam")]
#[test_case(Grammar::Go ; "go")]
#[test_case(Grammar::Hcl ; "hcl")]
#[test_case(Grammar::Html ; "html")]
#[test_case(Grammar::Java ; "java")]
#[test_case(Grammar::JavaScript ; "javascript")]
#[test_case(Grammar::Json ; "json")]
#[test_case(Grammar::Kotlin ; "kotlin")]
#[test_case(Grammar::Lua ; "lua")]
#[test_case(Grammar::Make ; "make")]
#[test_case(Grammar::Markdown ; "markdown")]
#[test_case(Grammar::Nix ; "nix")]
#[test_case(Grammar::ObjectiveC ; "objective_c")]
#[test_case(Grammar::Php ; "php")]
#[test_case(Grammar::Proto ; "proto")]
#[test_case(Grammar::Python ; "python")]
#[test_case(Grammar::Ruby ; "ruby")]
#[test_case(Grammar::Rust ; "rust")]
#[test_case(Grammar::Scala ; "scala")]
#[test_case(Grammar::Sql ; "sql")]
#[test_case(Grammar::Starlark ; "starlark")]
#[test_case(Grammar::Swift ; "swift")]
#[test_case(Grammar::TlaPlus ; "tlaplus")]
#[test_case(Grammar::Toml ; "toml")]
#[test_case(Grammar::TypeScript ; "typescript")]
#[test_case(Grammar::Tsx ; "tsx")]
#[test_case(Grammar::Typst ; "typst")]
#[test_case(Grammar::Xml ; "xml")]
#[test_case(Grammar::Yaml ; "yaml")]
#[test_case(Grammar::Zig ; "zig")]
fn the_guest_answers_like_native_tree_sitter(grammar: Grammar) {
    let runtime = SyntaxRuntime::shared().expect("the syntax runtime loads");
    let language = runtime
        .language(grammar)
        .expect("the guest describes the grammar");
    let mut report = Report::new(grammar.name());
    compare_language(&mut report, &native(grammar), &language);
    let files = repository_files();
    let samples = corpus(grammar, &files);
    assert!(
        samples.iter().any(|sample| !sample.source.is_empty()),
        "{} has no file in this repository and no sample",
        grammar.name()
    );
    let tagged: Vec<Sample> = files
        .iter()
        .filter_map(|path| {
            let language = SourceLanguage::from_path(path)?;
            (language.grammar() == grammar && node_grammar(language) != grammar)
                .then(|| read_sample(path, Some(language)))
                .flatten()
        })
        .collect();
    for sample in samples
        .iter()
        .chain(spread(tagged, FILES_PER_GRAMMAR).iter())
    {
        let mut report_for = Report::new(format!("{}: {}", grammar.name(), sample.label));
        let native = native_parse(grammar, &sample.source, &[]);
        if depends_on_allocator(grammar, &native) {
            continue;
        }
        let document = Document::parse(
            &runtime,
            &language,
            sample.source.clone(),
            &ParseOptions::default(),
        )
        .unwrap_or_else(|error| panic!("{}: the guest parses: {error}", sample.label));
        compare_trees(&mut report_for, &native, document.tree());
        report_for.check(
            || "to_sexp".into(),
            Ok(native.root_node().to_sexp()),
            document.to_sexp(document.root_node()),
        );
        if let Some(source_language) = sample
            .language
            .filter(|language| language.grammar() == grammar)
        {
            compare_tags(
                &mut report_for,
                &runtime,
                source_language,
                sample,
                &native,
                &document,
            );
        }
        report.found.append(&mut report_for.found);
        report.hidden += report_for.hidden;
    }
    for sample in samples.iter().filter(|sample| !sample.source.is_empty()) {
        let mut report_for = Report::new(format!(
            "{}: {} (included range)",
            grammar.name(),
            sample.label
        ));
        let range = middle_range(&sample.source);
        let native = native_parse(grammar, &sample.source, &[range]);
        if depends_on_allocator(grammar, &native) {
            continue;
        }
        let options = ParseOptions {
            included_ranges: vec![range],
            ..ParseOptions::default()
        };
        let tree = runtime
            .parse(grammar, &sample.source, &options)
            .unwrap_or_else(|error| panic!("{}: the guest parses a range: {error}", sample.label));
        compare_trees(&mut report_for, &native, &tree);
        report.found.append(&mut report_for.found);
        report.hidden += report_for.hidden;
    }
    for sample in samples
        .iter()
        .filter(|sample| !sample.source.is_empty())
        .take(EDITED_FILES_PER_GRAMMAR)
    {
        let mut report_for = Report::new(format!("{}: {} (edited)", grammar.name(), sample.label));
        let (edit, edited) = edit_of(&sample.source);
        let mut old = native_parse(grammar, &sample.source, &[]);
        old.edit(&native_edit(&edit));
        let mut parser = Parser::new();
        parser
            .set_language(&native(grammar))
            .expect("grammar loads");
        let reparsed = parser
            .parse(&edited, Some(&old))
            .expect("native reparse succeeds");
        if depends_on_allocator(grammar, &reparsed) {
            continue;
        }
        let mut document = Document::parse(
            &runtime,
            &language,
            sample.source.clone(),
            &ParseOptions::default(),
        )
        .expect("the guest parses");
        document
            .edit(&edit, edited, &ParseOptions::default())
            .unwrap_or_else(|error| panic!("{}: the guest reparses: {error}", sample.label));
        compare_trees(&mut report_for, &reparsed, document.tree());
        report_for.check(
            || "to_sexp".into(),
            Ok(reparsed.root_node().to_sexp()),
            document.to_sexp(document.root_node()),
        );
        report.found.append(&mut report_for.found);
        report.hidden += report_for.hidden;
    }
    eprintln!(
        "{}: {} empty-range searches answered another node at the position natively",
        grammar.name(),
        report.hidden
    );
    assert!(report.found.is_empty(), "{}", report.found.join("\n"));
}

#[test]
fn a_listed_field_answers_like_native_tree_sitter_through_an_aliased_child() {
    let runtime = SyntaxRuntime::shared().expect("the syntax runtime loads");
    let native = native_parse(Grammar::Lua, LUA_DECLARATION.as_bytes(), &[]);
    let options = ParseOptions {
        fields: Some(&[LUA_OPERATOR_FIELD]),
        ..ParseOptions::default()
    };
    let tree = runtime
        .parse(Grammar::Lua, LUA_DECLARATION.as_bytes(), &options)
        .expect("the guest parses");
    let nodes = native_nodes(&native);
    let index = Index(
        nodes
            .iter()
            .enumerate()
            .map(|(position, node)| (node.id(), position))
            .collect(),
    );
    let inherited = nodes.iter().find_map(|node| {
        node.child_by_field_name(LUA_OPERATOR_FIELD)
            .filter(|operator| operator.parent() != Some(*node))
            .map(|_| *node)
    });
    assert!(
        inherited.is_some(),
        "no node of {LUA_DECLARATION:?} inherits {LUA_OPERATOR_FIELD} from a child"
    );
    for (position, expected) in nodes.iter().enumerate() {
        let node = tree.node(position).expect("the guest has every node");
        assert_eq!(
            ours(node.child_by_field_name(LUA_OPERATOR_FIELD)),
            index.of(expected.child_by_field_name(LUA_OPERATOR_FIELD)),
            "node {position} ({})",
            expected.kind()
        );
    }
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "is not in the ParseOptions::fields")]
fn looking_up_a_field_the_tree_was_parsed_without_panics_in_debug_builds() {
    let runtime = SyntaxRuntime::shared().expect("the syntax runtime loads");
    let options = ParseOptions {
        fields: Some(&[LUA_OPERATOR_FIELD]),
        ..ParseOptions::default()
    };
    let tree = runtime
        .parse(Grammar::Lua, LUA_FUNCTION.as_bytes(), &options)
        .expect("the guest parses");
    let _ = tree.root_node().child_by_field_name(LUA_BODY_FIELD);
}
