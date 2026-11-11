//! Atlassian Document Format, the JSON tree Jira keeps rich text in, as
//! markdown. Nodes it does not know fall back to their text, and nothing
//! deeper than [`MAX_DEPTH`] is read, so no document can exhaust the stack.

use serde_json::Value;

const MAX_DEPTH: usize = 48;
const TYPE: &str = "type";
const CONTENT: &str = "content";
const TEXT: &str = "text";
const ATTRS: &str = "attrs";
const MARKS: &str = "marks";
const BLOCK_SEPARATOR: &str = "\n\n";
const LINE_SEPARATOR: &str = "\n";
const SPACE: &str = " ";
const LINE_BREAK: &str = "  \n";
const BULLET: &str = "- ";
const QUOTE: &str = "> ";
const RULE: &str = "---";
const FENCE: char = '`';
const MIN_FENCE: usize = 3;
const MAX_HEADING: u64 = 6;
const HEADING_MARK: char = '#';
const CELL_SEPARATOR: &str = " | ";
const ROW_START: &str = "| ";
const ROW_END: &str = " |";
const HEADER_RULE: &str = "---";
const PIPE: &str = "|";
const ESCAPED_PIPE: &str = "\\|";
const MENTION_MARK: char = '@';
const DOC: &str = "doc";
const PARAGRAPH: &str = "paragraph";
const HARD_BREAK: &str = "hardBreak";
const HEADING: &str = "heading";
const BULLET_LIST: &str = "bulletList";
const ORDERED_LIST: &str = "orderedList";
const LIST_ITEM: &str = "listItem";
const CODE_BLOCK: &str = "codeBlock";
const BLOCKQUOTE: &str = "blockquote";
const PANEL: &str = "panel";
const RULE_NODE: &str = "rule";
const MENTION: &str = "mention";
const EMOJI: &str = "emoji";
const INLINE_CARD: &str = "inlineCard";
const BLOCK_CARD: &str = "blockCard";
const EMBED_CARD: &str = "embedCard";
const TABLE: &str = "table";
const LEVEL: &str = "level";
const ORDER: &str = "order";
const LANGUAGE: &str = "language";
const ID: &str = "id";
const SHORT_NAME: &str = "shortName";
const URL: &str = "url";
const HREF: &str = "href";
const CODE: &str = "code";
const LINK: &str = "link";
/// Marks that wrap their text, innermost first.
const WRAPPING_MARKS: [(&str, &str); 3] = [("em", "*"), ("strong", "**"), ("strike", "~~")];

/// `document` as markdown; an empty string for anything that is not a node.
pub(super) fn to_markdown(document: &Value) -> String {
    node(document, 0).trim_end().to_owned()
}

fn kind(node: &Value) -> &str {
    node.get(TYPE).and_then(Value::as_str).unwrap_or_default()
}

fn attr<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node.get(ATTRS)?.get(name)
}

fn attr_text<'a>(node: &'a Value, name: &str) -> Option<&'a str> {
    attr(node, name)?.as_str()
}

fn children(node: &Value) -> &[Value] {
    node.get(CONTENT)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn node(node: &Value, depth: usize) -> String {
    if depth > MAX_DEPTH {
        return String::new();
    }
    let depth = depth + 1;
    match kind(node) {
        DOC => blocks(children(node), depth),
        PANEL | BLOCKQUOTE => prefixed(&blocks(children(node), depth), QUOTE, QUOTE),
        PARAGRAPH => inline(children(node), depth),
        TEXT => marked(node),
        HARD_BREAK => LINE_BREAK.to_owned(),
        HEADING => {
            let level = attr(node, LEVEL)
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, MAX_HEADING);
            let marks = HEADING_MARK.to_string().repeat(level as usize);
            format!("{marks} {}", inline(children(node), depth))
        }
        BULLET_LIST => list(children(node), depth, |_| BULLET.to_owned()),
        ORDERED_LIST => {
            let start = attr(node, ORDER).and_then(Value::as_u64).unwrap_or(1);
            list(children(node), depth, |index| {
                format!("{}. ", start + index as u64)
            })
        }
        LIST_ITEM => children(node)
            .iter()
            .map(|child| self::node(child, depth))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(LINE_SEPARATOR),
        CODE_BLOCK => {
            let code = text_of(node, depth);
            let fence = FENCE
                .to_string()
                .repeat(longest_run(&code, FENCE).max(MIN_FENCE - 1) + 1);
            let language = attr_text(node, LANGUAGE).unwrap_or_default();
            format!("{fence}{language}{LINE_SEPARATOR}{code}{LINE_SEPARATOR}{fence}")
        }
        RULE_NODE => RULE.to_owned(),
        MENTION => attr_text(node, TEXT)
            .map(str::to_owned)
            .or_else(|| attr_text(node, ID).map(|id| format!("{MENTION_MARK}{id}")))
            .unwrap_or_default(),
        EMOJI => attr_text(node, TEXT)
            .or_else(|| attr_text(node, SHORT_NAME))
            .unwrap_or_default()
            .to_owned(),
        INLINE_CARD | BLOCK_CARD | EMBED_CARD => attr_text(node, URL)
            .map(|url| format!("<{url}>"))
            .unwrap_or_default(),
        TABLE => table(node, depth),
        _ => text_of(node, depth),
    }
}

/// Blocks, a blank line apart.
fn blocks(nodes: &[Value], depth: usize) -> String {
    nodes
        .iter()
        .map(|child| node(child, depth))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(BLOCK_SEPARATOR)
}

fn inline(nodes: &[Value], depth: usize) -> String {
    nodes.iter().map(|child| node(child, depth)).collect()
}

/// The text of `node` and everything under it, with no markup.
fn text_of(node: &Value, depth: usize) -> String {
    if depth > MAX_DEPTH {
        return String::new();
    }
    if let Some(text) = node.get(TEXT).and_then(Value::as_str) {
        return text.to_owned();
    }
    if kind(node) == HARD_BREAK {
        return LINE_SEPARATOR.to_owned();
    }
    let content = children(node);
    if content.is_empty() {
        return attr_text(node, TEXT).unwrap_or_default().to_owned();
    }
    content
        .iter()
        .map(|child| text_of(child, depth + 1))
        .collect()
}

fn marked(node: &Value) -> String {
    let mut text = node
        .get(TEXT)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let marks = node
        .get(MARKS)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let has = |name: &str| marks.iter().any(|mark| kind(mark) == name);
    if text.is_empty() {
        return text;
    }
    if has(CODE) {
        let ticks = FENCE.to_string().repeat(longest_run(&text, FENCE) + 1);
        text = format!("{ticks}{text}{ticks}");
    }
    for (name, wrap) in WRAPPING_MARKS {
        if has(name) {
            text = format!("{wrap}{text}{wrap}");
        }
    }
    if let Some(href) = marks
        .iter()
        .find(|mark| kind(mark) == LINK)
        .and_then(|mark| attr_text(mark, HREF))
    {
        text = format!("[{text}]({href})");
    }
    text
}

fn list(items: &[Value], depth: usize, marker: impl Fn(usize) -> String) -> String {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let marker = marker(index);
            let indent = SPACE.repeat(marker.len());
            prefixed(&node(item, depth), &marker, &indent)
        })
        .collect::<Vec<_>>()
        .join(LINE_SEPARATOR)
}

/// `text` with `first` before its first line and `rest` before every other
/// non-empty one.
fn prefixed(text: &str, first: &str, rest: &str) -> String {
    text.lines()
        .enumerate()
        .map(|(index, line)| match index {
            0 => format!("{first}{line}"),
            _ if line.is_empty() => rest.trim_end().to_owned(),
            _ => format!("{rest}{line}"),
        })
        .collect::<Vec<_>>()
        .join(LINE_SEPARATOR)
}

/// A pipe table whose first row is its header.
fn table(node: &Value, depth: usize) -> String {
    let rows: Vec<Vec<String>> = children(node)
        .iter()
        .map(|row| {
            children(row)
                .iter()
                .map(|cell| {
                    text_of(cell, depth)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(SPACE)
                        .replace(PIPE, ESCAPED_PIPE)
                })
                .collect()
        })
        .filter(|cells: &Vec<String>| !cells.is_empty())
        .collect();
    let Some(width) = rows.iter().map(Vec::len).max() else {
        return String::new();
    };
    let line = |cells: &[String]| {
        let padded: Vec<&str> = (0..width)
            .map(|index| cells.get(index).map_or("", String::as_str))
            .collect();
        format!("{ROW_START}{}{ROW_END}", padded.join(CELL_SEPARATOR))
    };
    let rule = vec![HEADER_RULE.to_owned(); width];
    let mut lines = vec![line(&rows[0]), line(&rule)];
    lines.extend(rows[1..].iter().map(|row| line(row)));
    lines.join(LINE_SEPARATOR)
}

fn longest_run(text: &str, char: char) -> usize {
    text.split(|other| other != char)
        .map(str::len)
        .max()
        .unwrap_or_default()
}
