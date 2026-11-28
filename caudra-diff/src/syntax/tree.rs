use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU16;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use unicode_segmentation::UnicodeSegmentation;
use workcell_syntax_runtime::abi::Status;
use workcell_syntax_runtime::{
    Document, Limits, Node as ParsedNode, ParseOptions, Range as ParsedRange, SyntaxError,
    SyntaxRuntime, SyntaxTree as ParsedTree, TreeCursor,
};

use super::budget::{Budget, PARSE_DEADLINE};
use super::inject::{self, Side};
use super::language::Grammar;
use crate::FallbackReason;

const ERROR_RATIO_DENOMINATOR: usize = 5;
/// A node's kind is its grammar's kind id under its layer's bits, so kinds
/// of the file's grammar and of code embedded in it never collide.
const LAYER_SHIFT: u32 = 16;
const CHAIN_FIELD: &str = "left";
const OPERATOR_FIELD: &str = "operator";
const NAME_FIELD: &str = "name";
/// Every field looked up by name, which the guest then answers as native
/// tree-sitter does. `CHAIN_FIELD` is read from the cursor and needs no entry.
const LOOKED_UP_FIELDS: &[&str] = &[NAME_FIELD, OPERATOR_FIELD];

pub(super) struct Node {
    pub kind: u32,
    pub field: Option<NonZeroU16>,
    pub name: Option<Range<usize>>,
    pub bytes: Range<usize>,
    pub parent: Option<usize>,
    pub children: Range<usize>,
    pub end: usize,
    pub height: usize,
    pub hash: u64,
    pub error: bool,
    pub punct: bool,
    pub named: bool,
    pub tokens: Range<usize>,
}

pub(super) struct Token {
    pub node: usize,
    pub leading_trivia: Range<usize>,
}

/// An open parsed node during normalization. A chain link shares the `id` of
/// the operand chain it continues.
struct Frame<'t> {
    id: usize,
    error: bool,
    node: ParsedNode<'t>,
}

pub(super) struct Tree<'a> {
    pub source: &'a str,
    pub nodes: Vec<Node>,
    pub children: Vec<usize>,
    pub tokens: Vec<Token>,
    pub lines: Vec<Range<usize>>,
}

/// Parses `source` and the code embedded in it, all within one parse deadline.
pub(super) fn parse(
    runtime: &SyntaxRuntime,
    source: &str,
    grammar: Grammar,
    budget: &mut Budget,
) -> Result<Side, FallbackReason> {
    budget.gate(source)?;
    let started = budget.clock.map(|_| Instant::now());
    let shared = Arc::from(source.as_bytes());
    let root = run_parser(runtime, grammar, &shared, Vec::new(), started, budget)?;
    let injections = inject::collect(runtime, source, &shared, grammar, &root, started, budget)?;
    Ok(Side { root, injections })
}

/// Parses `included_ranges` of `source`, or all of it when empty, in the
/// syntax guest, stopping at the parse deadline or the budget's, whichever
/// comes first.
pub(super) fn run_parser(
    runtime: &SyntaxRuntime,
    grammar: Grammar,
    source: &Arc<[u8]>,
    included_ranges: Vec<ParsedRange>,
    started: Option<Instant>,
    budget: &Budget,
) -> Result<Document, FallbackReason> {
    let options = ParseOptions {
        included_ranges,
        deadline: [
            started.map(|start| start + PARSE_DEADLINE),
            budget.deadline_at(),
        ]
        .into_iter()
        .flatten()
        .min(),
        limits: Limits {
            max_nodes: u32::try_from(budget.tree_nodes).unwrap_or(u32::MAX),
            ..Limits::MAX
        },
        fields: Some(LOOKED_UP_FIELDS),
        ..ParseOptions::default()
    };
    let parsed = runtime
        .language(grammar.guest())
        .and_then(|language| Document::parse(runtime, &language, Arc::clone(source), &options))
        .map_err(|error| fallback(&error, budget))?;
    budget.deadline()?;
    if started.is_some_and(|start| start.elapsed() >= PARSE_DEADLINE) {
        return Err(FallbackReason::ParseDeadline);
    }
    Ok(parsed)
}

/// The line engine's reason for a parse the guest did not finish. A runtime
/// that never loaded is a parser the file could not get, as a grammar that
/// would not load was; anything else the guest did wrong is a fault.
pub(super) fn fallback(error: &SyntaxError, budget: &Budget) -> FallbackReason {
    match error {
        SyntaxError::Deadline => budget
            .deadline()
            .err()
            .unwrap_or(FallbackReason::ParseDeadline),
        SyntaxError::Refused(Status::TooManyNodes) => FallbackReason::TreeNodes,
        SyntaxError::Unavailable(_) => FallbackReason::Parser,
        error => {
            tracing::debug!(%error, "the syntax guest did not parse a diff side");
            FallbackReason::ParserFault
        }
    }
}

impl<'a> Tree<'a> {
    #[cfg(test)]
    pub fn parse(
        source: &'a str,
        grammar: Grammar,
        budget: &mut Budget,
    ) -> Result<Self, FallbackReason> {
        let runtime = SyntaxRuntime::shared().map_err(|error| fallback(&error, budget))?;
        let side = parse(&runtime, source, grammar, budget)?;
        Self::new(source, &side, grammar, budget)
    }

    pub fn new(
        source: &'a str,
        side: &Side,
        grammar: Grammar,
        budget: &mut Budget,
    ) -> Result<Self, FallbackReason> {
        let mut counted = inspect(side.root.tree(), source.len(), 0, budget)?;
        for injection in &side.injections {
            counted = inspect(injection.tree.tree(), source.len(), counted, budget)?;
        }
        let mut tree = Self {
            source,
            nodes: Vec::new(),
            children: Vec::new(),
            tokens: Vec::new(),
            lines: Vec::new(),
        };
        tree.walk(side.root.tree(), grammar, 0, None, Some(side), budget)?;
        tree.finish(budget)?;
        Ok(tree)
    }

    /// Adds `parsed`'s nodes under `root_parent`, grafting each injection of
    /// `side` in place of its host's text.
    fn walk(
        &mut self,
        parsed: &ParsedTree,
        grammar: Grammar,
        layer: u32,
        root_parent: Option<usize>,
        side: Option<&Side>,
        budget: &mut Budget,
    ) -> Result<(), FallbackReason> {
        let source = self.source;
        let tree = self;
        let mut cursor = parsed.walk();
        let mut parents: Vec<Frame<'_>> = Vec::new();
        loop {
            budget.check()?;
            let node = cursor.node();
            let under_error = node.is_error()
                || node.is_missing()
                || parents.last().is_some_and(|frame| frame.error);
            if let Some(&Frame { id, .. }) = parents
                .last()
                .filter(|frame| continues_chain(source, &cursor, frame.node))
                && cursor.goto_first_child()
            {
                parents.push(Frame {
                    id,
                    error: under_error,
                    node,
                });
                continue;
            }
            let parent = parents.last().map(|frame| frame.id).or(root_parent);
            let id = tree.nodes.len();
            if id >= budget.tree_nodes {
                return Err(FallbackReason::TreeNodes);
            }
            let kind = layer << LAYER_SHIFT | u32::from(node.kind_id());
            let injection = side
                .filter(|_| !under_error)
                .and_then(|side| side.grafted_at(node));
            let atom = injection.is_none() && grammar.atom(node.kind());
            tree.nodes.push(Node {
                kind,
                field: cursor.field_id(),
                name: node
                    .child_by_field_name(NAME_FIELD)
                    .map(|name| name.byte_range()),
                bytes: node.byte_range(),
                parent,
                children: 0..0,
                end: id + 1,
                height: 1,
                hash: 0,
                error: under_error || node.has_error(),
                punct: grammar.punctuation(node.kind()),
                named: node.is_named(),
                tokens: tree.tokens.len()..tree.tokens.len(),
            });
            if let Some(parent) = parent {
                tree.nodes[parent].children.end += 1;
            }
            if injection.is_none() && !atom && cursor.goto_first_child() {
                parents.push(Frame {
                    id,
                    error: under_error,
                    node,
                });
                continue;
            }
            if let Some(injection) = injection {
                tree.walk(
                    injection.tree.tree(),
                    injection.grammar,
                    injection.layer,
                    Some(id),
                    None,
                    budget,
                )?;
            } else if atom {
                for (offset, word) in source[node.byte_range()].split_word_bound_indices() {
                    budget.check()?;
                    let start = node.start_byte() + offset;
                    let child = tree.nodes.len();
                    if child >= budget.tree_nodes {
                        return Err(FallbackReason::TreeNodes);
                    }
                    tree.nodes.push(Node {
                        kind,
                        field: None,
                        name: None,
                        bytes: start..start + word.len(),
                        parent: Some(id),
                        children: 0..0,
                        end: child + 1,
                        height: 1,
                        hash: 0,
                        error: under_error,
                        punct: false,
                        named: false,
                        tokens: tree.tokens.len()..tree.tokens.len() + 1,
                    });
                    tree.nodes[id].children.end += 1;
                    tree.push_token(child);
                }
            } else if !source[node.byte_range()].trim().is_empty() {
                tree.push_token(id);
            }
            tree.nodes[id].end = tree.nodes.len();
            tree.nodes[id].tokens.end = tree.tokens.len();
            loop {
                budget.check()?;
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return Ok(());
                }
                if let Some(Frame { id: parent, .. }) = parents.pop() {
                    tree.nodes[parent].end = tree.nodes.len();
                    tree.nodes[parent].tokens.end = tree.tokens.len();
                }
            }
        }
    }

    fn push_token(&mut self, node: usize) {
        let previous = self
            .tokens
            .last()
            .map_or(0, |token| self.nodes[token.node].bytes.end);
        self.tokens.push(Token {
            node,
            leading_trivia: previous..self.nodes[node].bytes.start,
        });
    }

    fn finish(&mut self, budget: &mut Budget) -> Result<(), FallbackReason> {
        let mut total = 0;
        let mut positions = Vec::with_capacity(self.nodes.len());
        for node in &mut self.nodes {
            budget.check()?;
            let count = node.children.end;
            node.children = total..total + count;
            positions.push(total);
            total += count;
        }
        self.children.resize(total, 0);
        for (id, node) in self.nodes.iter().enumerate() {
            budget.check()?;
            if let Some(parent) = node.parent {
                self.children[positions[parent]] = id;
                positions[parent] += 1;
            }
        }
        for id in (0..self.nodes.len()).rev() {
            budget.check()?;
            let mut hash = DefaultHasher::new();
            self.nodes[id].kind.hash(&mut hash);
            let mut height = 1;
            if self.nodes[id].children.is_empty() {
                self.text(id).hash(&mut hash);
            } else {
                for &child in self.children(id) {
                    budget.check()?;
                    self.nodes[child].hash.hash(&mut hash);
                    self.nodes[child].field.hash(&mut hash);
                    height = height.max(self.nodes[child].height + 1);
                }
            }
            self.nodes[id].hash = hash.finish();
            self.nodes[id].height = height;
        }
        let mut offset = 0;
        for line in self.source.split_inclusive('\n') {
            budget.check()?;
            let text = line.strip_suffix('\n').unwrap_or(line);
            let text = text.strip_suffix('\r').unwrap_or(text);
            self.lines.push(offset..offset + text.len());
            offset += line.len();
        }
        Ok(())
    }

    pub fn children(&self, node: usize) -> &[usize] {
        &self.children[self.nodes[node].children.clone()]
    }
    pub fn text(&self, node: usize) -> &str {
        &self.source[self.nodes[node].bytes.clone()]
    }
    pub fn line_at(&self, byte: usize) -> usize {
        self.lines
            .partition_point(|range| range.start <= byte)
            .saturating_sub(1)
    }
    pub fn token_node(&self, token: usize) -> &Node {
        &self.nodes[self.tokens[token].node]
    }

    pub fn isomorphic(
        &self,
        own: usize,
        other: &Self,
        theirs: usize,
        budget: &mut Budget,
    ) -> Result<bool, FallbackReason> {
        let left = &self.nodes[own];
        let right = &other.nodes[theirs];
        if left.hash != right.hash || left.end - own != right.end - theirs {
            return Ok(false);
        }
        for offset in 0..left.end - own {
            budget.check()?;
            let a = &self.nodes[own + offset];
            let b = &other.nodes[theirs + offset];
            if a.kind != b.kind
                || a.children.len() != b.children.len()
                || (offset > 0 && a.field != b.field)
                || (a.children.is_empty() && self.text(own + offset) != other.text(theirs + offset))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Whether the cursor's node is the left operand of `parent` with the same
/// operator, as in `a + b + c`. Its operands then join the parent's children,
/// so a long chain is one wide node instead of a deep left spine.
fn continues_chain(source: &str, cursor: &TreeCursor<'_>, parent: ParsedNode<'_>) -> bool {
    let node = cursor.node();
    let operator = |node: ParsedNode<'_>| {
        node.child_by_field_name(OPERATOR_FIELD)
            .map(|operator| &source[operator.byte_range()])
    };
    cursor.field_name() == Some(CHAIN_FIELD)
        && node.kind_id() == parent.kind_id()
        && operator(node).is_some_and(|own| operator(parent) == Some(own))
}

/// Counts `tree`'s nodes on top of `counted`, and refuses a tree too large or
/// mostly errors.
fn inspect(
    tree: &ParsedTree,
    bytes: usize,
    counted: usize,
    budget: &mut Budget,
) -> Result<usize, FallbackReason> {
    let mut cursor = tree.walk();
    let mut count = counted;
    let mut error_end = 0;
    let mut error_bytes = 0;
    loop {
        budget.check()?;
        count += 1;
        budget.cost.tree_nodes = budget.cost.tree_nodes.max(count);
        if count > budget.tree_nodes {
            return Err(FallbackReason::TreeNodes);
        }
        let node = cursor.node();
        if node.is_error() || node.is_missing() {
            let range = node.byte_range();
            error_bytes += range.end.saturating_sub(error_end.max(range.start));
            error_end = error_end.max(range.end);
            if node.is_missing() {
                error_bytes += 1;
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            budget.check()?;
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return if error_bytes.saturating_mul(ERROR_RATIO_DENOMINATOR) > bytes {
                    Err(FallbackReason::ErrorRatio)
                } else {
                    Ok(count)
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_source_languages::Language;
    use workcell_syntax_runtime::SyntaxRuntime;

    use super::{LAYER_SHIFT, Tree};
    use crate::syntax::{budget::Budget, language::Grammar};

    const TREE: &str = "normalization preserves syntax and literal contents, but excludes trivia";
    const CHAIN: &str =
        "a same-operator chain is one wide node, while mixed operators keep nesting";
    const CHAIN_OPERANDS: usize = 40;
    const OPERANDS: &str = "{operands}";
    const EMBEDDED: &str =
        "code a browser runs is a TypeScript subtree, unless it fails to parse alone";

    fn height(grammar: Grammar, template: &str, operators: &[&str], operands: usize) -> usize {
        let mut expression = String::from("a0");
        for index in 1..operands {
            expression.push_str(operators[index % operators.len()]);
            expression.push_str(&format!("a{index}"));
        }
        let source = template.replace(OPERANDS, &expression);
        let budget = &mut Budget::deterministic();
        Tree::parse(&source, grammar, budget).unwrap().nodes[0].height
    }

    #[test_case(Grammar::Language(Language::Rust), "fn f() { x = {operands}; }\n", &[" + "], true; "rust_sum")]
    #[test_case(Grammar::Language(Language::Go), "package p\n\nvar x = {operands}\n", &[" + "], true; "go_concatenation")]
    #[test_case(Grammar::Language(Language::Python), "x = {operands}\n", &[" or "], true; "python_boolean")]
    #[test_case(Grammar::Language(Language::TypeScript), "const x = {operands};\n", &[" || "], true; "typescript_logical")]
    #[test_case(Grammar::Language(Language::Rust), "fn f() { x = {operands}; }\n", &[" + ", " - "], false; "mixed_operators")]
    fn operator_chains_flatten(grammar: Grammar, template: &str, operators: &[&str], flat: bool) {
        let pair = height(grammar, template, operators, 2);
        let chain = height(grammar, template, operators, CHAIN_OPERANDS);
        assert_eq!(chain == pair, flat, "{CHAIN}: {pair} {chain}");
    }

    #[test_case(Grammar::Language(Language::Rust), "fn f(){x();}", "fn f() {\n  x();\n}\n", true; "formatting")]
    #[test_case(Grammar::Language(Language::Python), "if x:\n    a()\n    b()\n", "if x:\n    a()\nb()\n", false; "semantic indentation")]
    #[test_case(Grammar::Language(Language::Python), "x = 'a b'\n", "x = 'a  b'\n", false; "literal whitespace")]
    fn tree_identity(grammar: Grammar, before: &str, after: &str, expected: bool) {
        let budget = &mut Budget::deterministic();
        let before = Tree::parse(before, grammar, budget).unwrap();
        let after = Tree::parse(after, grammar, budget).unwrap();
        assert_eq!(
            before.isomorphic(0, &after, 0, budget).unwrap(),
            expected,
            "{TREE}"
        );
    }

    #[test_case("---\nfunction greet(name: string) {\n  return name;\n}\n---\n<p>hi</p>\n", "function_declaration", &["function greet(name: string) {\n  return name;\n}"]; "frontmatter")]
    #[test_case("<script>\nfunction greet() {}\n</script>\n<script type=\"module\">\nfunction start() {}\n</script>\n", "function_declaration", &["function greet() {}", "function start() {}"]; "scripts")]
    #[test_case("<a href={link(page)}>Go</a>\n", "call_expression", &["link(page)"]; "attribute expression")]
    #[test_case("<p>{format(title)}</p>\n", "call_expression", &["format(title)"]; "template expression")]
    #[test_case("<script type=\"application/json\">\nfunction greet() {}\n</script>\n", "function_declaration", &[]; "json script")]
    #[test_case("{show(items) && <p>hi</p>}\n", "call_expression", &[]; "expression wrapping an element")]
    #[test_case("---\nfunction greet() {}\nconst = ;\n---\n", "function_declaration", &[]; "syntax error")]
    fn embedded_code_parses_as_typescript(source: &str, kind: &str, expected: &[&str]) {
        let typescript = SyntaxRuntime::shared()
            .and_then(|runtime| runtime.language(Grammar::Language(Language::TypeScript).guest()))
            .expect("the guest parses TypeScript");
        let kind = 1 << LAYER_SHIFT | u32::from(typescript.id_for_node_kind(kind, true));
        let tree = Tree::parse(source, Grammar::Astro, &mut Budget::deterministic()).unwrap();
        let found: Vec<&str> = (0..tree.nodes.len())
            .filter(|&node| tree.nodes[node].kind == kind)
            .map(|node| tree.text(node))
            .collect();
        assert_eq!(found, expected, "{EMBEDDED}");
    }
}
