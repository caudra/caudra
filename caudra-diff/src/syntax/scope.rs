use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use workcell_source_languages::{CaptureRole, Language, SymbolKind};
use workcell_syntax_runtime::{
    Document, Node, Point, Query, QueryOptions, SyntaxError, SyntaxRuntime,
};

use super::inject::Side;
use super::language::Grammar;
use crate::{DiffHunk, DiffLine};

const SCOPE_KINDS: &[SymbolKind] = &[
    SymbolKind::Function,
    SymbolKind::Method,
    SymbolKind::Class,
    SymbolKind::Interface,
    SymbolKind::Module,
];
/// Rust's tags query captures the methods inside an `impl` but never the
/// block itself, which is still the scope a reader wants named.
const RUST_IMPL: &str = "impl_item";

type QueryKey = (Grammar, Language);

/// Both sides as tree-sitter parsed them, kept so scopes cost no second parse,
/// and the runtime that compiles the queries naming them.
#[derive(Debug)]
pub(crate) struct Parsed {
    pub runtime: SyntaxRuntime,
    pub grammar: Grammar,
    pub before: Side,
    pub after: Side,
}

/// Where a hunk's first change sits: its 0-indexed row, and the first row the
/// hunk shows, on the side that holds the change.
struct Anchor {
    after: bool,
    row: usize,
    first_shown: usize,
}

impl Parsed {
    /// Names each hunk's enclosing definition in the file's own code or the
    /// code embedded in it, with one tags-query pass per tree over only the
    /// top-level items the hunks touch.
    pub(crate) fn annotate(&self, path: &Path, before: &str, after: &str, hunks: &mut [DiffHunk]) {
        let scope_query = |grammar, language| query(&self.runtime, grammar, language);
        let root_query =
            Language::from_path(path).and_then(|language| scope_query(self.grammar, language));
        let anchors: Vec<Option<Anchor>> = hunks.iter().map(anchor).collect();
        for (is_after, side, source) in [(false, &self.before, before), (true, &self.after, after)]
        {
            let mut groups: BTreeMap<Option<usize>, Vec<(usize, &Anchor)>> = BTreeMap::new();
            for (index, anchor) in anchors.iter().enumerate() {
                if let Some(anchor) = anchor.as_ref().filter(|anchor| anchor.after == is_after) {
                    groups
                        .entry(side.owner(anchor.row))
                        .or_default()
                        .push((index, anchor));
                }
            }
            for (owner, members) in groups {
                let (tree, query, start) = match owner {
                    None => (&side.root, root_query, Point::default()),
                    Some(index) => {
                        let injection = &side.injections[index];
                        let query = injection
                            .grammar
                            .language()
                            .and_then(|language| scope_query(injection.grammar, language));
                        (&injection.tree, query, injection.start)
                    }
                };
                if let Some(query) = query {
                    name_scopes(query, tree, source, start, &members, hunks);
                }
            }
        }
    }
}

/// Names the scope of each member hunk whose change sits in `tree`, which
/// starts at `start`.
fn name_scopes(
    query: &Query,
    tree: &Document,
    source: &str,
    start: Point,
    members: &[(usize, &Anchor)],
    hunks: &mut [DiffHunk],
) {
    let targets: Vec<(usize, Node<'_>, usize)> = members
        .iter()
        .filter_map(|&(index, anchor)| {
            let point = Point::new(anchor.row, 0).max(start);
            let node = tree.root_node().descendant_for_point_range(point, point)?;
            Some((index, node, anchor.first_shown))
        })
        .collect();
    let Some(range) = targets
        .iter()
        .map(|&(_, node, _)| top_level(node))
        .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
    else {
        return;
    };
    let Some(definitions) = definitions(query, tree, range) else {
        return;
    };
    for (index, node, first_shown) in targets {
        hunks[index].scope =
            enclosing(node, &definitions, first_shown).map(|definition| header(source, definition));
    }
}

fn anchor(hunk: &DiffHunk) -> Option<Anchor> {
    let after = hunk
        .lines
        .iter()
        .any(|line| matches!(line, DiffLine::Added(_) | DiffLine::Reindented { .. }));
    let first_shown = if after {
        hunk.after_start
    } else {
        hunk.before_start
    }
    .saturating_sub(1);
    let mut row = first_shown;
    for line in &hunk.lines {
        let (on_before, on_after) = line.sides();
        let on_side = if after { on_after } else { on_before };
        if on_side && !matches!(line, DiffLine::Unchanged(_)) {
            return Some(Anchor {
                after,
                row,
                first_shown,
            });
        }
        row += usize::from(on_side);
    }
    None
}

fn top_level(node: Node<'_>) -> Range<usize> {
    let mut current = node;
    while let Some(parent) = current.parent().filter(|parent| parent.parent().is_some()) {
        current = parent;
    }
    current.byte_range()
}

fn definitions(query: &Query, tree: &Document, range: Range<usize>) -> Option<HashSet<usize>> {
    let names = query.capture_names();
    let options = QueryOptions {
        byte_range: Some(range),
        ..QueryOptions::default()
    };
    let matches = tree
        .matches(query, tree.root_node(), &options)
        .inspect_err(|error| tracing::debug!(%error, "the scope query did not run"))
        .ok()?;
    Some(
        matches
            .iter()
            .flat_map(|matched| matched.captures())
            .filter(|capture| is_scope(&names[capture.index as usize]))
            .map(|capture| capture.node.id())
            .collect(),
    )
}

fn enclosing<'tree>(
    node: Node<'tree>,
    definitions: &HashSet<usize>,
    first_shown: usize,
) -> Option<Node<'tree>> {
    let mut current = Some(node);
    while let Some(candidate) = current {
        if candidate.start_position().row < first_shown
            && (definitions.contains(&candidate.id()) || candidate.kind() == RUST_IMPL)
        {
            return Some(candidate);
        }
        current = candidate.parent();
    }
    None
}

fn header(source: &str, definition: Node<'_>) -> String {
    let line_start = definition.start_byte() - definition.start_position().column;
    source[line_start..]
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn is_scope(capture: &str) -> bool {
    matches!(CaptureRole::classify(capture), CaptureRole::Definition(kind) if SCOPE_KINDS.contains(&kind))
}

/// The language's tags query compiled against the parser the syntax engine
/// used, which differs for TSX and JSX. Built once per pairing for the life of
/// the process, or tried again on the next diff when the guest failed rather
/// than the query. Patterns that cannot name a scope stay enabled. Disabling
/// them makes each guest instance compile the query twice, which doubled the
/// golden pairs' first-use time (3.3 s to 6.3 s) to save about 2% per diff.
fn query(runtime: &SyntaxRuntime, grammar: Grammar, language: Language) -> Option<&'static Query> {
    static COMPILED: OnceLock<Mutex<HashMap<QueryKey, Option<&'static Query>>>> = OnceLock::new();
    let mut cache = COMPILED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(&compiled) = cache.get(&(grammar, language)) {
        return compiled;
    }
    let compiled = match runtime.query(grammar.guest(), language.tags_source()) {
        Ok(query) => Some(&*Box::leak(Box::new(query))),
        Err(SyntaxError::Query(_)) => None,
        Err(error) => {
            tracing::debug!(%error, ?language, "the scope query did not compile");
            return None;
        }
    };
    cache.insert((grammar, language), compiled);
    compiled
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use test_case::test_case;

    use crate::{Engine, diff_untimed};

    const SCOPE: &str = "a hunk names the innermost definition whose header it does not show";
    const FALLBACK: &str = "an error-heavy file must reach the line engine after parsing";
    const FILLER_LINES: usize = 6;
    const ERROR_BYTES: usize = 400;

    fn filler(indent: &str, statement: &str) -> String {
        format!("{indent}{statement}\n").repeat(FILLER_LINES)
    }

    fn scopes(path: &str, before: &str) -> Vec<Option<String>> {
        let after = before.replace("old", "new");
        diff_untimed(Some(Path::new(path)), before, &after)
            .hunks
            .into_iter()
            .map(|hunk| hunk.scope)
            .collect()
    }

    #[test_case("a.rs", format!("struct S;\nimpl S {{\n    fn method(&self) {{\n{}        old();\n    }}\n}}\n", filler("        ", "keep();")), Some("fn method(&self) {"); "rust method inside impl")]
    #[test_case("a.rs", format!("impl S {{\n{}    const C: u8 = old();\n}}\n", filler("    ", "const K: u8 = 1;")), Some("impl S {"); "rust impl item outside any method")]
    #[test_case("a.py", format!("class Shape:\n    def area(self):\n{}        return old()\n", filler("        ", "keep()")), Some("def area(self):"); "python method in class")]
    #[test_case("a.ts", format!("export class Shape {{\n  area(): number {{\n{}    return old();\n  }}\n}}\n", filler("    ", "keep();")), Some("area(): number {"); "typescript method in class")]
    #[test_case("a.tsx", format!("export class Shape {{\n  area(): number {{\n{}    return old();\n  }}\n}}\n", filler("    ", "keep();")), Some("area(): number {"); "tsx method in class")]
    #[test_case("a.py", format!("def outer():\n    def inner():\n{}        return old()\n", filler("        ", "keep()")), Some("def inner():"); "nested function picks the innermost")]
    #[test_case("a.py", format!("class Shape:\n{}    def area(self):\n        return old()\n", filler("    ", "size = 1")), Some("class Shape:"); "visible method header yields its class")]
    #[test_case("a.rs", "fn visible() {\n    old();\n}\n".to_owned(), None; "header in context")]
    #[test_case("a.txt", format!("fn f() {{\n{}    old();\n}}\n", filler("    ", "keep();")), None; "path without a grammar")]
    #[test_case("a.astro", format!("---\nfunction total(items) {{\n{}  return oldTotal();\n}}\n---\n<p>{{total(items)}}</p>\n", filler("  ", "keep();")), Some("function total(items) {"); "astro frontmatter function")]
    #[test_case("a.astro", format!("<script>\nclass Menu {{\n  open() {{\n{}    oldMenu();\n  }}\n}}\n</script>\n", filler("    ", "keep();")), Some("open() {"); "astro script method")]
    #[test_case("a.html", format!("<script>\nclass Menu {{\n  open() {{\n{}    oldMenu();\n  }}\n}}\n</script>\n", filler("    ", "keep();")), Some("open() {"); "html script method")]
    #[test_case("a.astro", format!("---\nfunction total() {{}}\n---\n<main>\n{}  <p>old</p>\n</main>\n", filler("  ", "<p>keep</p>")), None; "astro template")]
    fn names_the_enclosing_definition(path: &str, before: String, expected: Option<&str>) {
        assert_eq!(
            scopes(path, &before),
            [expected.map(str::to_owned)],
            "{SCOPE}"
        );
    }

    #[test]
    fn line_fallback_keeps_scopes() {
        let before = format!(
            "fn tolerant() {{\n{}    old();\n}}\n{}\n",
            filler("    ", "keep();"),
            "%".repeat(ERROR_BYTES)
        );
        let after = before.replace("old", "new");
        let found = diff_untimed(Some(Path::new("a.rs")), &before, &after);
        assert!(matches!(found.engine, Engine::Line(_)), "{FALLBACK}");
        assert_eq!(
            found.hunks[0].scope.as_deref(),
            Some("fn tolerant() {"),
            "{SCOPE}"
        );
    }
}
