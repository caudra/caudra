use workcell_syntax_runtime::Node;

use super::common::{ExtractResult, preceding_doc_start, trim_ascii_whitespace};
use crate::index::{
    model::{Entry, ParsedSkeleton, Section},
    render::{compact_whitespace, format_skeleton},
    traversal::Context,
};

const IMPORT_SEPARATOR: &str = ": ";
const ALIAS_SEPARATOR: &str = " as ";
const ITEM_SEPARATOR: &str = ", ";
const NO_PARAMETERS: &str = "()";
const PARAMETERS_OPEN: char = '(';
const INCLUDE_KEYWORD: &str = "include";
const HEADING_MARKER: u8 = b'=';
const ITEMS_START: &str = ":";
const WILDCARD: &str = "*";
const DOC_MARKER: &str = "///";
const BANNER_MARKER: &str = "////";

/// File-scope `let` bindings, imports and includes, then every heading with the lines up to the
/// next heading of the same or a higher level.
pub(super) fn extract(root: Node<'_>, context: &Context<'_>) -> ExtractResult<ParsedSkeleton> {
    let mut entries = Vec::new();
    for child in context.named_children(root)? {
        if child.kind() != "code" {
            continue;
        }
        for statement in context.named_children(child)? {
            if let Some(mut entry) = statement_entry(statement, context)? {
                if let Some(start) = preceding_doc_start(child, context, is_doc_comment, None)? {
                    entry.range.start = entry.range.start.min(start);
                }
                entries.push(entry);
            }
        }
    }
    let mut headings = Vec::new();
    collect_headings(root, context, &mut headings)?;
    let document_end = root.end_position().row + 1;
    for index in 0..headings.len() {
        let level = headings[index].0;
        let end = headings[index + 1..]
            .iter()
            .find(|(candidate, _)| *candidate <= level)
            .map_or(document_end, |(_, entry)| {
                entry.range.start.saturating_sub(1)
            });
        headings[index].1.range.end = end;
    }
    entries.extend(headings.into_iter().map(|(_, entry)| entry));
    format_skeleton(&entries, &[], None, IMPORT_SEPARATOR, context)
}

fn is_doc_comment(node: Node<'_>, context: &Context<'_>) -> bool {
    let text = context.text(node);
    node.kind() == "line_comment"
        && text.starts_with(DOC_MARKER)
        && !text.starts_with(BANNER_MARKER)
}

fn statement_entry(node: Node<'_>, context: &Context<'_>) -> ExtractResult<Option<Entry>> {
    Ok(match node.kind() {
        "let_binding" => binding(node, context)?,
        "module_import" => import(node, context)?,
        "module_include" => context.field(node, "source")?.map(|source| {
            Entry::import(
                node,
                vec![vec![context.text(source).to_owned()]],
                Some(INCLUDE_KEYWORD.to_owned()),
            )
        }),
        _ => None,
    })
}

/// `let f(x) = …` and `let f = x => …` are functions with their parameters, any other binding a
/// constant named by its pattern.
fn binding(node: Node<'_>, context: &Context<'_>) -> ExtractResult<Option<Entry>> {
    if let Some(name) = context.field(node, "name")? {
        let parameters = context
            .field(node, "parameters")?
            .map_or(NO_PARAMETERS, |parameters| context.text(parameters));
        return Ok(Some(Entry::item(
            Section::Function,
            node,
            format!("{}{}", context.text(name), compact_whitespace(parameters)),
        )));
    }
    let Some(pattern) = context.field(node, "pattern")? else {
        return Ok(None);
    };
    let name = compact_whitespace(context.text(pattern));
    let closure = context
        .field(node, "value")?
        .filter(|value| value.kind() == "closure");
    let Some(closure) = closure else {
        return Ok(Some(Entry::item(Section::Constant, node, name)));
    };
    let parameters = context
        .field(closure, "parameters")?
        .map_or("", |parameters| context.text(parameters));
    let parameters = compact_whitespace(parameters);
    let text = if parameters.starts_with(PARAMETERS_OPEN) {
        format!("{name}{parameters}")
    } else {
        format!("{name}({parameters})")
    };
    Ok(Some(Entry::item(Section::Function, node, text)))
}

/// `import "m.typ": a, b as c` lists its items after the module, and `import "m.typ" as m` keeps
/// its alias.
fn import(node: Node<'_>, context: &Context<'_>) -> ExtractResult<Option<Entry>> {
    let Some(source) = context.field(node, "source")? else {
        return Ok(None);
    };
    let mut module = context.text(source).to_owned();
    if let Some(alias) = context.field(node, "alias")? {
        module.push_str(ALIAS_SEPARATOR);
        module.push_str(context.text(alias));
    }
    let mut path = vec![module];
    let items = context
        .children(node)?
        .into_iter()
        .skip_while(|child| child.kind() != ITEMS_START)
        .filter(|child| !child.is_extra() && (child.is_named() || child.kind() == WILDCARD))
        .map(|item| compact_whitespace(context.text(item)))
        .collect::<Vec<_>>();
    if !items.is_empty() {
        path.push(items.join(ITEM_SEPARATOR));
    }
    Ok(Some(Entry::import(node, vec![path], None)))
}

fn collect_headings(
    node: Node<'_>,
    context: &Context<'_>,
    headings: &mut Vec<(usize, Entry)>,
) -> ExtractResult<()> {
    if node.kind() == "heading" {
        let compacted = compact_whitespace(context.text(node));
        let text = trim_ascii_whitespace(&compacted);
        let level = text
            .bytes()
            .take_while(|byte| *byte == HEADING_MARKER)
            .count();
        headings.push((level, Entry::item(Section::Heading, node, text)));
        return Ok(());
    }
    for child in context.named_children(node)? {
        collect_headings(child, context, headings)?;
    }
    Ok(())
}
