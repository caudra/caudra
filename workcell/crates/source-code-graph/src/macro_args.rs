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
//! 7. The braces of a macro that stands where an item can, `cfg_rt! { fn spawn() {} }`, are tried
//!    as items first, and so are the groups in them, except arm bodies and function bodies. Items
//!    are read like the rest of the file: definitions, imports and every call.
//!
//! Parsing each token tree alone costs less than parsing one copy of the file with everything else
//! blanked out, and one tree that is not an expression cannot spoil its neighbours.

use std::collections::HashMap;

use workcell_source_languages::{CaptureRole, ReferenceKind};
use workcell_syntax_runtime::{Node, QueryOptions};

use crate::extract::{
    Captured, ExtractLimits, Extraction, FILE_KIND, Fragment, ItemScope, MACRO_DEFINITION_KIND,
    MACRO_INVOCATION_KIND, PATH_SEPARATOR, in_test_scope, owner_name, parse_options,
};
use crate::model::{ByteSpan, CallForm};
use crate::resolve::{RUST_BUILTIN_METHODS, SELF_VALUE};

/// Deepest nesting followed through macros in macro arguments and groups in rejected token trees.
const MAX_NESTING: usize = 16;
/// Largest macro body tried as items. One that nearly is parses to its end before it fails, and is
/// then parsed again as an expression.
const MAX_ITEMS_BYTES: usize = 256 * 1024;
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
const ITEM_LIST_KIND: &str = "declaration_list";
const IMPL_KIND: &str = "impl_item";
const TRAIT_KIND: &str = "trait_item";
const MODULE_KIND: &str = "mod_item";
const WHERE_KIND: &str = "where_clause";
const TYPE_NAME_KIND: &str = "type_identifier";
const ITEM_KIND_SUFFIX: &str = "_item";
/// Items whose node kind does not end in [`ITEM_KIND_SUFFIX`].
const OTHER_ITEM_KINDS: &[&str] = &[
    "associated_type",
    "empty_statement",
    "extern_crate_declaration",
    MACRO_DEFINITION_KIND,
    MACRO_INVOCATION_KIND,
    "use_declaration",
];
const FN: &str = "fn";
const ARROW: &str = "=>";
const COMMA: &str = ",";
const SEMICOLON: &str = ";";

/// Reads into `extraction` the arguments of the macro invocations among `macros`, the invocation
/// and definition nodes of the tree of `file`.
pub(crate) fn read(extraction: &mut Extraction<'_>, file: Fragment<'_>, macros: &[Node<'_>]) {
    let matchers: HashMap<&str, Vec<&str>> = macros
        .iter()
        .filter(|node| node.kind() == MACRO_DEFINITION_KIND)
        .filter_map(|node| matcher_words(*node, file.source))
        .collect();
    let mut reader = Reader {
        extraction,
        matchers: &matchers,
    };
    reader.invocations(
        macros,
        Place {
            fragment: file,
            items: Some(ItemScope::default()),
            matcher_words: &[],
            depth: 0,
        },
    );
}

/// The text a token tree is read from, and what applies to it.
#[derive(Clone, Copy)]
struct Place<'a> {
    fragment: Fragment<'a>,
    /// What surrounds the items here, where items can stand.
    items: Option<ItemScope<'a>>,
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

struct Reader<'a, 'b> {
    extraction: &'a mut Extraction<'b>,
    matchers: &'a HashMap<&'a str, Vec<&'a str>>,
}

impl Reader<'_, '_> {
    fn invocations(&mut self, macros: &[Node<'_>], place: Place<'_>) {
        for node in macros {
            if node.kind() == MACRO_INVOCATION_KIND {
                self.invocation(*node, place);
            }
        }
    }

    fn invocation(&mut self, node: Node<'_>, place: Place<'_>) {
        let source = place.fragment.source;
        let children = children(node);
        let Some(name) = children
            .first()
            .and_then(|path| last_segment(&source[path.byte_range()]))
        else {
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
            items: place
                .items
                .and_then(|outer| item_scope(node, source, outer, self.extraction.limits)),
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
        if let Some(scope) = place.items
            && self.items(tree, scope, place)
        {
            return;
        }
        let holds_a_call = holds_a_call(&place.fragment.source[tree.byte_range()]);
        if holds_a_call && self.parse(tree, tree.end_byte(), Shape::Group, place) {
            return;
        }
        if (holds_a_call || place.items.is_some()) && place.depth < MAX_NESTING {
            self.rejected_group(tree, place.deeper());
        }
    }

    /// The arm bodies and `{ … }` groups of a token tree that is not one expression. Its other
    /// tokens are the macro's own syntax. Without a separator between two arms, where the first
    /// one's body ends is unknown, so only its groups are tried.
    fn rejected_group(&mut self, tree: Node<'_>, place: Place<'_>) {
        let source = place.fragment.source;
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
                for (position, group) in piece.iter().enumerate() {
                    if !is_block(*group, source) {
                        continue;
                    }
                    let runs = (after_arrow && (ends || position == 0))
                        || follows_fn(&piece[..position], source);
                    let items = place.items.filter(|_| !runs);
                    self.group(*group, Place { items, ..place });
                }
            }
            first = index + 1;
            after_arrow = arrow;
        }
    }

    /// Reads a `{ … }` group's body as items, and returns whether it is only items.
    fn items(&mut self, tree: Node<'_>, scope: ItemScope<'_>, place: Place<'_>) -> bool {
        let outer = place.fragment;
        if !is_block(tree, outer.source) {
            return false;
        }
        let body = tree.start_byte() + 1..tree.end_byte() - 1;
        if body.len() > MAX_ITEMS_BYTES {
            return false;
        }
        let fragment = Fragment {
            source: &outer.source[body.clone()],
            byte: outer.byte + body.start,
            row: outer.row + tree.start_position().row,
        };
        let Ok(parsed) = self.extraction.runtime.parse_with_matches(
            fragment.source.as_bytes(),
            &parse_options(),
            self.extraction.query,
            &QueryOptions::default(),
        ) else {
            return false;
        };
        if !is_items(parsed.tree().root_node()) {
            return false;
        }

        self.extraction.item_bodies.push(ByteSpan {
            start: outer.byte + body.start,
            end: outer.byte + body.end,
        });
        let macros = self.extraction.read(parsed.matches(), fragment, scope);
        if place.depth < MAX_NESTING {
            self.invocations(
                &macros,
                Place {
                    fragment,
                    items: Some(scope),
                    ..place.deeper()
                },
            );
        }
        true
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
        let outer = place.fragment;
        let start = first.start_byte();
        let source = format!("{}{SEMICOLON}", &outer.source[start..end]);
        let Extraction { runtime, query, .. } = *self.extraction;
        let Ok(parsed) = runtime.parse_with_matches(
            source.as_bytes(),
            &parse_options(),
            query,
            &QueryOptions::default(),
        ) else {
            return false;
        };
        if !is_expression(parsed.tree().root_node(), end - start, shape) {
            return false;
        }

        let fragment = Fragment {
            source: &source,
            byte: outer.byte + start,
            row: outer.row + first.start_position().row,
        };
        let mut nested = Vec::new();
        for matched in parsed.matches() {
            let Some(captured) = Captured::read(&matched, query.capture_names(), |_, _| {}) else {
                continue;
            };
            if captured.role != CaptureRole::Reference(ReferenceKind::Call) {
                continue;
            }
            let Some(reference) =
                captured.reference(ReferenceKind::Call, fragment, self.extraction.limits)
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
            if !self.extraction.has_room_for_a_reference() {
                return true;
            }
            self.extraction.facts.references.push(reference);
            if captured.node.kind() == MACRO_INVOCATION_KIND {
                nested.push(captured.node);
            }
        }
        if place.depth < MAX_NESTING {
            self.invocations(
                &nested,
                Place {
                    fragment,
                    items: None,
                    ..place.deeper()
                },
            );
        }
        true
    }
}

/// What surrounds the items an invocation stands for, or `None` where no item can stand. `outer`
/// surrounds the text the invocation is in.
fn item_scope<'a>(
    invocation: Node<'_>,
    source: &'a str,
    outer: ItemScope<'a>,
    limits: ExtractLimits,
) -> Option<ItemScope<'a>> {
    let parent = invocation.parent()?;
    let owner = match parent.kind() {
        FILE_KIND => outer.owner,
        ITEM_LIST_KIND => {
            let holder = parent.parent()?;
            let parts = children(holder);
            let named = match holder.kind() {
                IMPL_KIND => parts
                    .iter()
                    .rfind(|part| ![ITEM_LIST_KIND, WHERE_KIND].contains(&part.kind())),
                TRAIT_KIND => parts.iter().find(|part| part.kind() == TYPE_NAME_KIND),
                MODULE_KIND => None,
                _ => return None,
            };
            named.and_then(|name| owner_name(&source[name.byte_range()], limits))
        }
        _ => return None,
    };
    Some(ItemScope {
        owner,
        test: outer.test || in_test_scope(invocation, source.as_bytes()),
    })
}

/// Whether the parsed file holds items only, a macro invoked as a statement among them.
fn is_items(root: Node<'_>) -> bool {
    if root.has_error() || root.named_child_count() == 0 {
        return false;
    }
    let mut cursor = root.walk();
    root.named_children(&mut cursor).all(|child| {
        let kind = child.kind();
        kind.ends_with(ITEM_KIND_SUFFIX)
            || kind.ends_with(COMMENT_KIND_SUFFIX)
            || OTHER_ITEM_KINDS.contains(&kind)
            || (kind == STATEMENT_KIND
                && child
                    .named_child(0)
                    .is_some_and(|statement| statement.kind() == MACRO_INVOCATION_KIND))
    })
}

fn is_block(token: Node<'_>, source: &str) -> bool {
    token.kind() == TOKEN_TREE_KIND && source[token.byte_range()].starts_with('{')
}

/// Whether the block after `before` is a function's body: a `fn` stands between it and the block
/// before it.
fn follows_fn(before: &[Node<'_>], source: &str) -> bool {
    before
        .iter()
        .rev()
        .take_while(|token| !is_block(**token, source))
        .any(|token| &source[token.byte_range()] == FN)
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

fn last_segment(path: &str) -> Option<&str> {
    path.rsplit(PATH_SEPARATOR).next().map(str::trim)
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
    use workcell_source_languages::{Language, SymbolKind};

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

    /// The definitions of `source` as `owner::name`, in source order.
    fn defined(source: &str) -> Vec<String> {
        facts(source)
            .definitions
            .into_iter()
            .map(|definition| match definition.owner {
                Some(owner) => format!("{owner}::{}", definition.name),
                None => definition.name,
            })
            .collect()
    }

    #[test_case("cfg_rt! { pub struct Rt; pub fn spawn() {} }", &["Rt", "spawn"] ; "at the top of a file")]
    #[test_case("mod rt { cfg_rt! { fn spawn() {} } }", &["rt", "spawn"] ; "in a module")]
    #[test_case("impl<T> Clone for Rt<T> where T: Copy { cfg_rt! { fn clone(&self) {} } }", &["Rt::clone"] ; "in an impl")]
    #[test_case("trait Spawn: Sized { cfg_rt! { fn spawn() {} } }", &["Spawn", "Spawn::spawn"] ; "in a trait")]
    #[test_case("cfg_rt! { impl Rt { fn spawn() { fn inner() {} } } fn free() {} }", &["Rt::spawn", "inner", "free"] ; "an impl in a macro")]
    #[test_case("impl Rt { cfg_rt! { cfg_io! { fn spawn() {} } } }", &["Rt::spawn"] ; "a macro in a macro")]
    #[test_case("cfg_if! { if #[cfg(unix)] { fn a() {} } else { struct B; } }", &["a", "B"] ; "blocks between other tokens")]
    #[test_case("cfg_if! { if #[cfg(unix)] { impl Rt { fn a(&self) { b() } } } else { compile_error!(\"no\"); } }", &["Rt::a"] ; "a macro statement as an item")]
    #[test_case("variants! { stable: { struct OnlyType; }, unstable: { const N: u8 = 1; } }", &["OnlyType", "N"] ; "labelled blocks without a call")]
    #[test_case("thread_local! { static CURRENT: Cell<u8> = Cell::new(1); }", &["CURRENT"] ; "a static")]
    #[test_case("dsl! { fn get() -> u32 { fn ghost() {} } where }", &[] ; "a function body in other syntax")]
    #[test_case("router! { GET \"/u\" => { fn ghost() {} } }", &[] ; "an arm body")]
    #[test_case("router! { { fn ghost() {} } }", &[] ; "a bare block")]
    #[test_case("lazy_static! { static ref CURRENT: u8 = first(); }", &["CURRENT"] ; "a lazy static")]
    #[test_case("bitflags! { struct Flags: u8 { const ONE = first(); } }", &[] ; "almost an item")]
    #[test_case("run! { let a = first(); }", &[] ; "statements")]
    #[test_case("quote! { fn ghost() {} }", &[] ; "quoted items")]
    #[test_case("fn run() { cfg_rt! { fn ghost() {} } }", &["run"] ; "in a function body")]
    #[test_case("fn run() { wrap!({ impl Rt { cfg_rt! { fn ghost() {} } } }); }", &["run"] ; "in macro arguments")]
    fn a_macro_where_an_item_stands_defines_its_items(source: &str, expected: &[&str]) {
        assert_eq!(defined(source), expected);
    }

    #[test]
    fn an_item_in_a_macro_keeps_its_place_and_calls() {
        const SOURCE: &str = "
impl Rt {
    cfg_rt! {
        /// Starts größer work.
        pub fn spawn(
            &self,
        ) { self.queue(first().len()); assert!(second()) }
    }
}
";
        let facts = facts(SOURCE);
        let [spawn] = facts.definitions.as_slice() else {
            panic!("one definition: {:?}", facts.definitions);
        };
        assert_eq!(spawn.kind, SymbolKind::Method);
        assert_eq!((spawn.lines.start, spawn.lines.end), (5, 7));
        assert_eq!(spawn.signature.as_deref(), Some("pub fn spawn( &self, )"));
        assert_eq!(spawn.documentation.as_deref(), Some("Starts größer work."));
        assert_eq!(&SOURCE[spawn.name_span.start..spawn.name_span.end], "spawn");
        assert!(SOURCE[spawn.span.start..spawn.span.end].ends_with("assert!(second()) }"));
        let mut calls: Vec<_> = facts
            .references
            .iter()
            .filter(|reference| reference.enclosing == Some(0))
            .map(|reference| (reference.name.as_str(), reference.line))
            .collect();
        calls.sort_unstable();
        assert_eq!(
            calls,
            [
                ("assert", 7),
                ("first", 7),
                ("len", 7),
                ("queue", 7),
                ("second", 7)
            ]
        );
    }

    #[test_case("#[cfg(test)]\nmod checks { cfg_rt! { fn helper() {} } }" ; "around the macro")]
    #[test_case("#[cfg(test)]\ncfg_rt! { fn helper() {} }" ; "on the macro")]
    #[test_case("cfg_rt! { #[test]\nfn helper() {} }" ; "in the macro")]
    #[test_case("#[cfg(test)]\nmod checks { cfg_rt! { cfg_io! { fn helper() {} } } }" ; "around nested macros")]
    fn an_item_in_a_macro_takes_the_surrounding_test_scope(source: &str) {
        assert!(
            facts(source)
                .definitions
                .iter()
                .any(|definition| definition.name == "helper" && definition.test_scope)
        );
    }

    #[test_case("cfg_rt! { fn a() { x() } } cfg_not_rt! { fn a() { y() } }", &["a"] ; "two macros")]
    #[test_case("#[cfg(rt)] fn a() { x() } cfg_not_rt! { fn a() { y() } }", &["a"] ; "a plain item and a macro")]
    #[test_case("cfg_not_rt! { fn a() { x() } } #[cfg(rt)] fn a() { y() }", &["a"] ; "a macro and a plain item")]
    #[test_case("cfg_if! { if #[cfg(unix)] { fn a() { x() } } else { fn a() { y() } } }", &["a"] ; "two blocks of one macro")]
    #[test_case("cfg_rt! { mod m { fn a() { x() } } } cfg_not_rt! { mod m { fn a() { y() } } }", &["m", "a"] ; "in repeated modules")]
    #[test_case("cfg_rt! { impl D for T { fn a() { x() } } impl E for T { fn a() { y() } } }", &["T::a", "T::a"] ; "two impls in one macro")]
    #[test_case("impl D for T { fn a() { x() } } impl E for T { fn a() { y() } } cfg_rt! { struct S; }", &["T::a", "T::a", "S"] ; "two impls outside macros")]
    #[test_case("mod m { cfg_rt! { fn a() { x() } } } mod n { cfg_rt! { fn a() { y() } } }", &["m", "a", "n", "a"] ; "in different modules")]
    #[test_case("cfg_rt! { impl T { fn a() { x() } } } cfg_not_rt! { impl U { fn a() { y() } } }", &["T::a", "U::a"] ; "on different types")]
    #[test_case("cfg_rt! { fn a() { x() } } cfg_not_rt! { struct a { b: u8 } fn c() { y() } }", &["a", "a", "c"] ; "of different kinds")]
    fn items_repeated_under_exclusive_conditions_are_one(source: &str, expected: &[&str]) {
        assert_eq!(defined(source), expected);
        let facts = facts(source);
        for name in ["x", "y"] {
            let call = facts
                .references
                .iter()
                .find(|reference| reference.name == name)
                .expect("call");
            let caller = &facts.definitions[call.enclosing.expect("a caller")].name;
            assert!(["a", "c"].contains(&caller.as_str()), "{caller}");
        }
    }

    #[test_case(MAX_ITEMS_BYTES, 1 ; "at the limit")]
    #[test_case(MAX_ITEMS_BYTES + 1, 0 ; "past the limit")]
    fn a_macro_body_is_read_as_items_up_to_a_size(length: usize, expected: usize) {
        const ITEM: &str = "fn a() {}";
        let padding = " ".repeat(length - ITEM.len());
        assert_eq!(
            defined(&format!("cfg_rt! {{{ITEM}{padding}}}")).len(),
            expected
        );
    }
}
