//! Code embedded in another language, such as an Astro file's frontmatter and
//! scripts, parsed with its own grammar so the syntax engine diffs it as
//! code rather than as words.

use std::ops::Range;
use std::time::Instant;

use tree_sitter::{Node as ParsedNode, Parser, Point, Tree as ParsedTree};
use workcell_source_languages::Language;

use super::budget::Budget;
use super::language::Grammar;
use super::tree::run_parser;
use crate::FallbackReason;

/// Hosts past this many on one side stay atoms, so a template of thousands of
/// expressions costs no more than the parse budget allows.
const MAX_INJECTIONS: usize = 512;
const TYPESCRIPT: Grammar = Grammar::Language(Language::TypeScript);
const SCRIPT_ELEMENT: &str = "script_element";
const START_TAG: &str = "start_tag";
const ATTRIBUTE_NAME: &str = "attribute_name";
const TYPE_ATTRIBUTE: &str = "type";
const INTERPOLATION: &str = "html_interpolation";
/// `type` values a browser runs as JavaScript, matched case-insensitively.
const SCRIPT_TYPES: &[&str] = &[
    "",
    "module",
    "text/javascript",
    "application/javascript",
    "text/typescript",
];

/// A node kind whose text is code in `grammar` when `accepts` says so.
struct Host {
    kind: &'static str,
    grammar: Grammar,
    accepts: fn(ParsedNode<'_>, &str) -> bool,
}

/// On Starlight's 200 Astro pairs, non-moved changed lines fell from 1935 to
/// 1869 against diffing this code as words, with no pair worse and p95
/// latency up from 6.3 to 7.5 ms.
const ASTRO: &[Host] = &[
    Host {
        kind: "frontmatter_js_block",
        grammar: TYPESCRIPT,
        accepts: always,
    },
    Host {
        kind: "raw_text",
        grammar: TYPESCRIPT,
        accepts: runs_as_script,
    },
    Host {
        kind: "attribute_js_expr",
        grammar: TYPESCRIPT,
        accepts: always,
    },
    Host {
        kind: "permissible_text",
        grammar: TYPESCRIPT,
        accepts: sole_expression,
    },
];

/// On 200 HTML pairs with inline scripts from GoogleChrome/samples, 11 pairs
/// changed: the mean share of changed-line bytes marked fell from 19.5% to
/// 18.7%, with no pair worse.
const HTML: &[Host] = &[Host {
    kind: "raw_text",
    grammar: TYPESCRIPT,
    accepts: runs_as_script,
}];

/// One host's code as its own grammar parsed it. Its nodes carry document
/// offsets and positions, because the parse covered only the host's range.
#[derive(Debug)]
pub(crate) struct Injection {
    pub host: Range<usize>,
    pub host_kind: u16,
    pub start: Point,
    pub end: Point,
    pub grammar: Grammar,
    /// Which grammar's node kinds these are, so a kind id of one grammar
    /// never matches the same id of another.
    pub layer: u32,
    pub tree: ParsedTree,
}

/// A file as parsed: its own grammar's tree and the code embedded in it, in
/// document order.
#[derive(Debug)]
pub(crate) struct Side {
    pub root: ParsedTree,
    pub injections: Vec<Injection>,
}

impl Side {
    /// The injection whose host spans `row`, if any.
    pub fn owner(&self, row: usize) -> Option<usize> {
        self.injections
            .iter()
            .position(|injection| injection.start.row <= row && row <= injection.end.row)
    }

    /// The injection grafted at `node`, a node of the root tree.
    pub fn grafted_at(&self, node: ParsedNode<'_>) -> Option<&Injection> {
        let index = self
            .injections
            .binary_search_by_key(&node.start_byte(), |injection| injection.host.start)
            .ok()?;
        let injection = &self.injections[index];
        (injection.host_kind == node.kind_id() && injection.host.end == node.end_byte())
            .then_some(injection)
    }
}

/// Parses each host `grammar` embeds code in, keeping only clean parses: a
/// host whose code does not parse stays an atom.
pub(super) fn collect(
    source: &str,
    grammar: Grammar,
    root: &ParsedTree,
    started: Option<Instant>,
    budget: &mut Budget,
) -> Result<Vec<Injection>, FallbackReason> {
    let hosts = hosts(grammar);
    if hosts.is_empty() {
        return Ok(Vec::new());
    }
    let found = find(source, hosts, root, budget)?;
    let capped = found.len().saturating_sub(MAX_INJECTIONS);
    let mut parsers: Vec<(Grammar, Parser)> = Vec::new();
    let mut injections = Vec::new();
    let mut dropped = 0;
    for (node, host) in found.into_iter().take(MAX_INJECTIONS) {
        let index = match parsers.iter().position(|(own, _)| *own == host.grammar) {
            Some(index) => index,
            None => {
                let mut parser = Parser::new();
                parser
                    .set_language(&host.grammar.parser())
                    .map_err(|_| FallbackReason::Parser)?;
                parsers.push((host.grammar, parser));
                parsers.len() - 1
            }
        };
        let parser = &mut parsers[index].1;
        parser
            .set_included_ranges(&[node.range()])
            .map_err(|_| FallbackReason::Parser)?;
        let tree = run_parser(parser, source, started, budget)?;
        if tree.root_node().has_error() {
            dropped += 1;
            continue;
        }
        injections.push(Injection {
            host: node.byte_range(),
            host_kind: node.kind_id(),
            start: node.start_position(),
            end: node.end_position(),
            grammar: host.grammar,
            layer: layer(hosts, host.grammar),
            tree,
        });
    }
    if dropped + capped > 0 {
        tracing::debug!(
            ?grammar,
            hosts = injections.len() + dropped + capped,
            dropped,
            capped,
            "embedded code kept as words"
        );
    }
    Ok(injections)
}

fn hosts(grammar: Grammar) -> &'static [Host] {
    match grammar {
        Grammar::Astro => ASTRO,
        Grammar::Language(Language::Html) => HTML,
        Grammar::Tsx | Grammar::Language(_) => &[],
    }
}

/// 1 plus the first host of the same grammar, so every host in one grammar
/// shares its node kinds and the root grammar keeps layer 0.
fn layer(hosts: &[Host], grammar: Grammar) -> u32 {
    let first = hosts
        .iter()
        .position(|host| host.grammar == grammar)
        .unwrap_or_default();
    u32::try_from(first + 1).unwrap_or(u32::MAX)
}

fn find<'t>(
    source: &str,
    hosts: &'static [Host],
    root: &'t ParsedTree,
    budget: &mut Budget,
) -> Result<Vec<(ParsedNode<'t>, &'static Host)>, FallbackReason> {
    let mut found = Vec::new();
    let mut cursor = root.walk();
    loop {
        budget.check()?;
        let node = cursor.node();
        let host = hosts.iter().find(|host| {
            host.kind == node.kind()
                && !source[node.byte_range()].trim().is_empty()
                && (host.accepts)(node, source)
        });
        if let Some(host) = host {
            found.push((node, host));
        } else if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return Ok(found);
            }
        }
    }
}

fn always(_: ParsedNode<'_>, _: &str) -> bool {
    true
}

/// Script text a browser runs: in a `<script>` with no `type`, or one that
/// names JavaScript or TypeScript.
fn runs_as_script(node: ParsedNode<'_>, source: &str) -> bool {
    let Some(script) = node
        .parent()
        .filter(|parent| parent.kind() == SCRIPT_ELEMENT)
    else {
        return false;
    };
    let Some(tag) = script.named_child(0).filter(|tag| tag.kind() == START_TAG) else {
        return true;
    };
    let mut cursor = tag.walk();
    let script_type = tag.named_children(&mut cursor).find_map(|attribute| {
        let name = attribute.named_child(0)?;
        (name.kind() == ATTRIBUTE_NAME
            && source[name.byte_range()].eq_ignore_ascii_case(TYPE_ATTRIBUTE))
        .then(|| {
            attribute.named_child(1).map_or("", |value| {
                source[value.byte_range()].trim_matches(['"', '\''])
            })
        })
    });
    script_type.is_none_or(|value| {
        SCRIPT_TYPES
            .iter()
            .any(|known| value.trim().eq_ignore_ascii_case(known))
    })
}

/// The text of a `{ … }` that holds only code. One that wraps elements
/// splits into fragments no parser reads on their own.
fn sole_expression(node: ParsedNode<'_>, _: &str) -> bool {
    node.parent()
        .is_some_and(|parent| parent.kind() == INTERPOLATION && parent.named_child_count() == 1)
}
