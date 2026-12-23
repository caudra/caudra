//! Reads the calls written in the arguments of Rust macros.
//!
//! The grammar keeps `assert_eq!(f(), 1)` as one flat token tree, since only the macro decides what
//! its tokens mean, so the tags query sees the macro and none of the calls inside it. Each token
//! tree is therefore parsed again on its own, as an expression, and the same tags query runs over
//! the result. The rules, adapted from ripwire, keep a macro's own syntax from reading as calls:
//!
//! 1. A token tree counts only when all of it is one expression without an error: a tuple, a
//!    parenthesized expression, an array or a block.
//! 2. From any other token tree, only the bodies of its `=>` arms and its `{ … }` groups are tried.
//! 3. A macro inside accepted arguments is read the same way, to a fixed depth.
//! 4. Macros that take code as data are never read, and of a pattern macro only the first argument.
//! 5. A word a `macro_rules!` in the same file matches literally is syntax there, not a call.
//! 6. A method named like one of the standard library's is read only on `self`. Assertions call
//!    `len`, `contains` and `is_empty` mostly on standard values, and nothing here types them.
//!
//! Parsing each token tree alone costs less than parsing one copy of the file with everything else
//! blanked out, and one tree that is not an expression cannot spoil its neighbours.

use std::collections::HashMap;

use workcell_source_languages::{CaptureRole, ReferenceKind};
use workcell_syntax_runtime::{Node, Query, QueryOptions, SyntaxRuntime};

use crate::extract::{
    Captured, ExtractLimits, MACRO_DEFINITION_KIND, MACRO_INVOCATION_KIND, PATH_SEPARATOR,
    RawReference, parse_options,
};
use crate::model::CallForm;
use crate::resolve::{RUST_BUILTIN_METHODS, SELF_VALUE};

/// Deepest nesting followed through macros in macro arguments and groups in rejected token trees.
const MAX_NESTING: usize = 16;
/// Macros whose arguments are code to paste or print, or a configuration predicate.
const DATA_MACROS: &[&str] = &[
    "cfg",
    "concat_idents",
    "parse_quote",
    "parse_quote_spanned",
    "quote",
    "quote_spanned",
    "stringify",
];
/// Macros that take one expression and then a pattern, whose `Some(_)` only looks like a call.
const PATTERN_MACROS: &[&str] = &["assert_matches", "debug_assert_matches", "matches"];
/// What a token tree, delimiters included, parses as when its tokens are ordinary expressions.
const GROUP_KINDS: &[&str] = &[
    "array_expression",
    "block",
    "parenthesized_expression",
    "tuple_expression",
];
const TOKEN_TREE_KIND: &str = "token_tree";
const MATCHER_KIND: &str = "token_tree_pattern";
const REPEATED_MATCHER_KIND: &str = "token_repetition_pattern";
const RULE_KIND: &str = "macro_rule";
const IDENTIFIER_KIND: &str = "identifier";
const STATEMENT_KIND: &str = "expression_statement";
const EMPTY_STATEMENT_KIND: &str = "empty_statement";
const COMMENT_KIND_SUFFIX: &str = "_comment";
const ARROW: &str = "=>";
const COMMA: &str = ",";
const SEMICOLON: &str = ";";

/// Appends to `references` the calls in the arguments of the macro invocations among `macros`, the
/// invocation and definition nodes of `source`'s own tree. Returns whether the per-file reference
/// limit cut them short.
pub(crate) fn read(
    runtime: &SyntaxRuntime,
    query: &Query,
    limits: ExtractLimits,
    source: &str,
    macros: &[Node<'_>],
    references: &mut Vec<RawReference>,
) -> bool {
    let matchers: HashMap<&str, Vec<&str>> = macros
        .iter()
        .filter(|node| node.kind() == MACRO_DEFINITION_KIND)
        .filter_map(|node| matcher_words(*node, source))
        .collect();
    let mut reader = Reader {
        runtime,
        query,
        limits,
        matchers: &matchers,
        references,
        truncated: false,
    };
    let place = Place {
        source,
        byte: 0,
        row: 0,
        matcher_words: &[],
        depth: 0,
    };
    for node in macros {
        if node.kind() == MACRO_INVOCATION_KIND {
            reader.invocation(*node, place);
        }
    }
    reader.truncated
}

/// The text a token tree is read from, and what applies to the calls in it.
#[derive(Clone, Copy)]
struct Place<'a> {
    source: &'a str,
    /// Where `source` starts in the file.
    byte: usize,
    row: usize,
    /// Words the invoked macro matches literally.
    matcher_words: &'a [&'a str],
    depth: usize,
}

impl Place<'_> {
    fn deeper(self) -> Self {
        Self {
            depth: self.depth + 1,
            ..self
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Shape {
    /// A whole token tree with its delimiters.
    Group,
    /// One argument or arm body.
    Expression,
}

struct Reader<'a> {
    runtime: &'a SyntaxRuntime,
    query: &'a Query,
    limits: ExtractLimits,
    matchers: &'a HashMap<&'a str, Vec<&'a str>>,
    references: &'a mut Vec<RawReference>,
    truncated: bool,
}

impl Reader<'_> {
    fn invocation(&mut self, node: Node<'_>, place: Place<'_>) {
        let children = children(node);
        let Some(name) = children.first().and_then(|path| last_segment(*path, place)) else {
            return;
        };
        let Some(tree) = children
            .iter()
            .find(|child| child.kind() == TOKEN_TREE_KIND)
        else {
            return;
        };
        if DATA_MACROS.contains(&name) {
            return;
        }
        let place = Place {
            matcher_words: self.matchers.get(name).map_or(&[], Vec::as_slice),
            ..place
        };
        if PATTERN_MACROS.contains(&name) {
            let tokens = tokens(*tree);
            if let Some(comma) = tokens.iter().position(|token| token.kind() == COMMA) {
                self.expression(&tokens[..comma], tokens[comma], place);
            }
        } else {
            self.group(*tree, place);
        }
    }

    fn group(&mut self, tree: Node<'_>, place: Place<'_>) {
        let text = &place.source[tree.byte_range()];
        if !holds_a_call(text) || self.parse(tree, tree.end_byte(), Shape::Group, place) {
            return;
        }
        if place.depth < MAX_NESTING {
            self.rejected_group(tree, place.deeper());
        }
    }

    /// The arm bodies and `{ … }` groups of a token tree that is not one expression. Its other
    /// tokens are the macro's own syntax. Without a separator between two arms, where the first
    /// one's body ends is unknown, so only its groups are tried.
    fn rejected_group(&mut self, tree: Node<'_>, place: Place<'_>) {
        let tokens = tokens(tree);
        let mut first = 0;
        let mut after_arrow = false;
        for (index, token) in tokens.iter().enumerate() {
            let arrow = token.kind() == ARROW;
            let ends =
                index + 1 == tokens.len() || token.kind() == COMMA || token.kind() == SEMICOLON;
            if !arrow && !ends {
                continue;
            }
            let piece = &tokens[first..index];
            if !(after_arrow && ends && self.expression(piece, *token, place)) {
                for group in piece {
                    if group.kind() == TOKEN_TREE_KIND
                        && place.source[group.byte_range()].starts_with('{')
                    {
                        self.group(*group, place);
                    }
                }
            }
            first = index + 1;
            after_arrow = arrow;
        }
    }

    /// Reads the tokens up to `stop` as one expression, and returns whether they are one.
    fn expression(&mut self, tokens: &[Node<'_>], stop: Node<'_>, place: Place<'_>) -> bool {
        tokens
            .first()
            .is_some_and(|first| self.parse(*first, stop.start_byte(), Shape::Expression, place))
    }

    /// Parses the text from `first` to `end` as an expression statement, and when it is one, keeps
    /// its calls and reads the macros among them.
    fn parse(&mut self, first: Node<'_>, end: usize, shape: Shape, place: Place<'_>) -> bool {
        let start = first.start_byte();
        let source = format!("{}{SEMICOLON}", &place.source[start..end]);
        let Ok(parsed) = self.runtime.parse_with_matches(
            source.as_bytes(),
            &parse_options(),
            self.query,
            &QueryOptions::default(),
        ) else {
            return false;
        };
        if !is_expression(parsed.tree().root_node(), end - start, shape) {
            return false;
        }

        let inner = Place {
            source: &source,
            byte: place.byte + start,
            row: place.row + first.start_position().row,
            ..place
        };
        let mut nested = Vec::new();
        for matched in parsed.matches() {
            let Some(captured) = Captured::read(&matched, self.query.capture_names(), |_| {})
            else {
                continue;
            };
            if captured.role != CaptureRole::Reference(ReferenceKind::Call) {
                continue;
            }
            let Some(mut reference) =
                captured.reference(ReferenceKind::Call, source.as_bytes(), self.limits)
            else {
                continue;
            };
            let name = reference.name.as_str();
            let skipped = match reference.call_form {
                CallForm::Bare => place.matcher_words.contains(&name),
                CallForm::Member => {
                    reference.receiver.as_deref() != Some(SELF_VALUE)
                        && RUST_BUILTIN_METHODS.binary_search(&name).is_ok()
                }
                CallForm::Qualified | CallForm::Macro => false,
            };
            if skipped {
                continue;
            }
            if captured.node.kind() == MACRO_INVOCATION_KIND {
                nested.push(captured.node);
            }
            if self.references.len() >= self.limits.max_references_per_file {
                self.truncated = true;
                return true;
            }
            reference.byte += inner.byte;
            reference.line += inner.row;
            reference.name_span.start += inner.byte;
            reference.name_span.end += inner.byte;
            self.references.push(reference);
        }
        if place.depth < MAX_NESTING {
            for invocation in nested {
                self.invocation(invocation, inner.deeper());
            }
        }
        true
    }
}

/// Whether the parsed file is one expression statement over its first `length` bytes.
fn is_expression(root: Node<'_>, length: usize, shape: Shape) -> bool {
    if root.has_error() {
        return false;
    }
    let mut cursor = root.walk();
    let mut statements = root.named_children(&mut cursor).filter(|child| {
        child.kind() != EMPTY_STATEMENT_KIND && !child.kind().ends_with(COMMENT_KIND_SUFFIX)
    });
    let (Some(statement), None) = (statements.next(), statements.next()) else {
        return false;
    };
    statement.kind() == STATEMENT_KIND
        && (shape == Shape::Expression
            || statement.named_child(0).is_some_and(|expression| {
                GROUP_KINDS.contains(&expression.kind()) && expression.byte_range() == (0..length)
            }))
}

/// Whether a token tree's text can hold a call: past its own delimiter, a `(` after a name or a
/// generic argument list, or a macro invocation. Text in a string can pass, which only costs a
/// parse.
fn holds_a_call(tree: &str) -> bool {
    let mut previous = None;
    tree.bytes().skip(1).any(|byte| {
        let opens = match previous {
            Some(b'!') => matches!(byte, b'(' | b'[' | b'{'),
            Some(before) => {
                byte == b'('
                    && (before == b'>'
                        || before == b'_'
                        || before.is_ascii_alphanumeric()
                        || !before.is_ascii())
            }
            None => false,
        };
        if !byte.is_ascii_whitespace() {
            previous = Some(byte);
        }
        opens
    })
}

fn children<'tree>(node: Node<'tree>) -> Vec<Node<'tree>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

/// A token tree's tokens after its opening delimiter, the closing one included, without comments.
fn tokens(tree: Node<'_>) -> Vec<Node<'_>> {
    let mut tokens = children(tree);
    tokens.retain(|token| !token.kind().ends_with(COMMENT_KIND_SUFFIX));
    if !tokens.is_empty() {
        tokens.remove(0);
    }
    tokens
}

fn last_segment<'a>(path: Node<'_>, place: Place<'a>) -> Option<&'a str> {
    place.source[path.byte_range()]
        .rsplit(PATH_SEPARATOR)
        .next()
        .map(str::trim)
}

/// A `macro_rules!` definition's name and the words its matchers spell right before a `( … )`.
fn matcher_words<'a>(definition: Node<'_>, source: &'a str) -> Option<(&'a str, Vec<&'a str>)> {
    let parts = children(definition);
    let name = parts.iter().find(|part| part.kind() == IDENTIFIER_KIND)?;
    let mut words = Vec::new();
    let mut pending: Vec<Node<'_>> = parts
        .iter()
        .filter(|part| part.kind() == RULE_KIND)
        .filter_map(|rule| rule.named_child(0))
        .collect();
    while let Some(matcher) = pending.pop() {
        let tokens = children(matcher);
        for pair in tokens.windows(2) {
            if pair[0].kind() == IDENTIFIER_KIND
                && pair[1].kind() == MATCHER_KIND
                && source[pair[1].byte_range()].starts_with('(')
            {
                words.push(&source[pair[0].byte_range()]);
            }
        }
        pending.extend(
            tokens
                .into_iter()
                .filter(|token| [MATCHER_KIND, REPEATED_MATCHER_KIND].contains(&token.kind())),
        );
    }
    Some((&source[name.byte_range()], words))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_source_languages::Language;

    use super::*;
    use crate::extract::{FileFacts, extract};

    fn facts(source: &str) -> FileFacts {
        extract(source, Language::Rust, ExtractLimits::default()).expect("parses")
    }

    /// The names called from `run`, macros included, in source order.
    fn calls(source: &str) -> Vec<String> {
        let facts = facts(source);
        let run = facts
            .definitions
            .iter()
            .position(|definition| definition.name == "run");
        let mut calls: Vec<_> = facts
            .references
            .iter()
            .filter(|reference| {
                reference.kind == ReferenceKind::Call && run.is_some() && reference.enclosing == run
            })
            .collect();
        calls.sort_by_key(|reference| reference.name_span.start);
        for call in &calls {
            assert_eq!(
                &source[call.name_span.start..call.name_span.end],
                call.name,
                "a call's span must be its name in the file"
            );
            assert_eq!(
                call.line,
                source[..call.byte].matches('\n').count() + 1,
                "a call's line must be its line in the file"
            );
        }
        calls.into_iter().map(|call| call.name.clone()).collect()
    }

    #[test_case("assert_eq!(first(), second(1));", &["assert_eq", "first", "second"] ; "assertion arguments")]
    #[test_case("assert_eq!(\n    first(),\n\n    second(1),\n);", &["assert_eq", "first", "second"] ; "arguments over several lines")]
    #[test_case("format!(\"{}\", value.render());", &["format", "render"] ; "format arguments")]
    #[test_case("format!(\"{x}\", x = Widget::new());", &["format", "new"] ; "a named format argument")]
    #[test_case("assert!(matches!(first(), Some(_)));", &["assert", "matches", "first"] ; "a macro inside a macro")]
    #[test_case("vec![first(); count()];", &["vec", "first", "count"] ; "a repeated element")]
    #[test_case("vec![first(), second::<u8>()];", &["vec", "first", "second"] ; "a turbofish element")]
    #[test_case("block! { let a = first(); second(a) }", &["block", "first", "second"] ; "a block")]
    #[test_case("tokio::select! { x = ready() => first(x), else => { second() } }", &["select", "first", "second"] ; "arm bodies but not patterns")]
    #[test_case("select! { x = a => { first(x) } y = b => { second(y) } }", &["select", "first", "second"] ; "arms without separators")]
    #[test_case("select! { x = a => // why\n first(x), }", &["select", "first"] ; "a comment before an arm body")]
    #[test_case("matches!(first(), Some(1) | Other(_));", &["matches", "first"] ; "only the first argument of a pattern macro")]
    #[test_case("matches!(\n first(), // why\n Some(1));", &["matches", "first"] ; "a pattern macro over several lines")]
    #[test_case("assert_eq!(values.len(), self.len() + first());", &["assert_eq", "len", "first"] ; "a standard method only on self")]
    #[test_case("quote!(first());", &["quote"] ; "quoted code")]
    #[test_case("cfg!(any(unix, windows));", &["cfg"] ; "a configuration predicate")]
    #[test_case("route!(GET first() -> second()); assert!(third());", &["route", "assert", "third"] ; "a tree that is not an expression beside one that is")]
    #[test_case("assert!(ready, \"call first() (now)\");", &["assert"] ; "text in a string")]
    #[test_case("assert_eq!(\"größer\", first()); assert!(second(\"ß\"));", &["assert_eq", "first", "assert", "second"] ; "text outside ascii")]
    fn reads_the_calls_in_macro_arguments(body: &str, expected: &[&str]) {
        assert_eq!(
            calls(&format!("// ä\nfn run() {{\n    {body}\n}}\n")),
            expected
        );
    }

    #[test]
    fn a_word_the_macro_matches_literally_is_not_a_call() {
        const SOURCE: &str = "
macro_rules! wrap {
    (literal ( $x:expr ), $f:ident) => { $f($x) };
    ($(each ( $y:expr )),*) => { other() };
}
fn run() {
    wrap!(literal(first()), second);
    wrap!(each(third()));
    keep!(literal(1));
}
";
        assert_eq!(
            calls(SOURCE),
            ["wrap", "first", "wrap", "third", "keep", "literal"]
        );
    }

    #[test]
    fn a_macro_definition_yields_no_call() {
        let facts = facts("macro_rules! wrap { ($x:expr) => { helper($x) }; }");
        assert!(facts.references.is_empty());
    }

    #[test]
    fn arguments_keep_receivers_and_qualifiers_but_no_definitions_or_mentions() {
        let facts = facts(
            "fn run() { wrap!({ use a::Imported; fn inner() {} store.save(crate::Widget::new()) }); }",
        );
        let call = |name: &str| {
            facts
                .references
                .iter()
                .find(|reference| reference.name == name)
                .expect("call")
        };
        assert_eq!(call("save").receiver.as_deref(), Some("store"));
        assert_eq!(call("save").call_form, CallForm::Member);
        assert_eq!(call("new").qualifier.as_deref(), Some("Widget"));
        assert_eq!(facts.definitions.len(), 1);
        assert!(facts.mentions.is_empty());
        assert!(
            facts
                .references
                .iter()
                .all(|reference| reference.kind == ReferenceKind::Call)
        );
    }

    #[test_case(MAX_NESTING, true ; "at the limit")]
    #[test_case(MAX_NESTING + 1, false ; "past the limit")]
    fn nesting_is_followed_to_a_fixed_depth(depth: usize, read: bool) {
        let source = format!(
            "fn run() {{ {}inner(){}; }}",
            "wrap!(".repeat(depth + 1),
            ")".repeat(depth + 1)
        );
        assert_eq!(calls(&source).contains(&"inner".to_owned()), read);
    }

    #[test]
    fn the_reference_limit_counts_calls_in_arguments() {
        let facts = extract(
            "fn run() { assert!(first() && second() && third()); }",
            Language::Rust,
            ExtractLimits {
                max_references_per_file: 2,
                ..ExtractLimits::default()
            },
        )
        .expect("parses");
        assert_eq!(facts.references.len(), 2);
        assert!(facts.references_truncated);
    }
}
