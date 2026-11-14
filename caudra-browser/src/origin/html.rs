//! Finds where an element the HTML parser made starts in the document the server sent.

use serde::Deserialize;

/// Elements whose content is text up to their own end tag, never markup.
const RAW_TEXT: &[&str] = &[
    "script",
    "style",
    "textarea",
    "title",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "noscript",
    "plaintext",
];
const COMMENT_START: &str = "<!--";
const COMMENT_END: &str = "-->";
const ENTITIES: &[(&str, &str)] = &[
    ("&quot;", "\""),
    ("&#39;", "'"),
    ("&apos;", "'"),
    ("&lt;", "<"),
    ("&gt;", ">"),
    ("&amp;", "&"),
];

/// What the page says of an element, to tell it from others in the source: its tag, `id` and
/// `class` attributes, and its place among the elements in the page that share all three.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Signature {
    pub tag: String,
    pub id: Option<String>,
    pub class: Option<String>,
    pub index: usize,
    pub count: usize,
}

struct StartTag {
    offset: usize,
    name: String,
    id: Option<String>,
    class: Option<String>,
}

/// The line and column, counted from 1, where the element `signature` describes starts in
/// `html`: the only start tag that matches, or the one at its place when the source has as many
/// matches as the page.
pub(crate) fn locate(html: &str, signature: &Signature) -> Option<(u32, u32)> {
    let tag = signature.tag.to_ascii_lowercase();
    let id = signature.id.as_deref().map(normalize);
    let class = signature.class.as_deref().map(normalize);
    let matches: Vec<usize> = start_tags(html)
        .into_iter()
        .filter(|start| start.name == tag && start.id == id && start.class == class)
        .map(|start| start.offset)
        .collect();
    let offset = match matches.len() {
        1 => matches[0],
        count if count == signature.count => *matches.get(signature.index)?,
        _ => return None,
    };
    let before = &html[..offset];
    let line = before.matches('\n').count() + 1;
    let column = before[before.rfind('\n').map_or(0, |at| at + 1)..]
        .chars()
        .count()
        + 1;
    Some((u32::try_from(line).ok()?, u32::try_from(column).ok()?))
}

fn normalize(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode(value: &str) -> String {
    ENTITIES
        .iter()
        .fold(value.to_owned(), |text, (entity, character)| {
            text.replace(entity, character)
        })
}

fn start_tags(html: &str) -> Vec<StartTag> {
    let bytes = html.as_bytes();
    let mut tags = Vec::new();
    let mut at = 0;
    while let Some(found) = html[at..].find('<') {
        at += found;
        let rest = &html[at..];
        if let Some(comment) = rest.strip_prefix(COMMENT_START) {
            at = comment.find(COMMENT_END).map_or(html.len(), |end| {
                at + COMMENT_START.len() + end + COMMENT_END.len()
            });
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") || rest.starts_with("</") {
            at = rest.find('>').map_or(html.len(), |end| at + end + 1);
            continue;
        }
        let name_end = rest[1..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == ':'))
            .map_or(rest.len(), |end| end + 1);
        if name_end == 1 || !bytes[at + 1].is_ascii_alphabetic() {
            at += 1;
            continue;
        }
        let name = rest[1..name_end].to_ascii_lowercase();
        let (attributes, end) = attributes(&rest[name_end..]);
        let lookup = |wanted: &str| {
            attributes
                .iter()
                .find(|(name, _)| name == wanted)
                .map(|(_, value)| normalize(&decode(value)))
        };
        let content_end = RAW_TEXT
            .contains(&name.as_str())
            .then(|| closing_tag(html, at + name_end + end, &name));
        tags.push(StartTag {
            offset: at,
            id: lookup("id"),
            class: lookup("class"),
            name,
        });
        at = content_end.unwrap_or(at + name_end + end);
    }
    tags
}

/// Where the first `</name` at or after `from` starts, in any case, or the end of `html`.
fn closing_tag(html: &str, from: usize, name: &str) -> usize {
    let mut at = from;
    while let Some(found) = html.get(at..).and_then(|rest| rest.find("</")) {
        let start = at + found;
        if html
            .get(start + 2..start + 2 + name.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name))
        {
            return start;
        }
        at = start + 2;
    }
    html.len()
}

/// The attributes of a start tag whose name ended just before `text`, names lowercased, and how
/// far into `text` the tag ends.
fn attributes(text: &str) -> (Vec<(String, String)>, usize) {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    loop {
        while at < bytes.len() && (bytes[at].is_ascii_whitespace() || bytes[at] == b'/') {
            at += 1;
        }
        if at >= bytes.len() {
            return (found, at);
        }
        if bytes[at] == b'>' {
            return (found, at + 1);
        }
        let name_start = at;
        while at < bytes.len()
            && !bytes[at].is_ascii_whitespace()
            && !matches!(bytes[at], b'=' | b'>' | b'/')
        {
            at += 1;
        }
        let name = text[name_start..at].to_ascii_lowercase();
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let mut value = String::new();
        if at < bytes.len() && bytes[at] == b'=' {
            at += 1;
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            let value_start;
            match bytes.get(at) {
                Some(quote @ (b'"' | b'\'')) => {
                    value_start = at + 1;
                    at = text[value_start..]
                        .find(char::from(*quote))
                        .map_or(text.len(), |end| value_start + end);
                    value = text[value_start..at].to_owned();
                    at = (at + 1).min(text.len());
                }
                _ => {
                    value_start = at;
                    while at < bytes.len() && !bytes[at].is_ascii_whitespace() && bytes[at] != b'>'
                    {
                        at += 1;
                    }
                    value = text[value_start..at].to_owned();
                }
            }
        }
        if name_start == at {
            at += 1;
        } else if !name.is_empty() {
            found.push((name, value));
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const PAGE: &str = "<!doctype html>\n<html><head><title>a <p id=x> b</title>\n<script>if (a<b) document.write('<p id=\"x\">')</script>\n<!-- <p id=x> -->\n</head><body>\n  <p id=\"x\" class=\"a  b\">one</p>\n<p class='card'>c1</p><p class=card>c2</p>\n<p\n  class=\"card\"\n>c3</p>\n<a href=\"/?a=1&amp;b=2\" title='x > y' class=\"&amp;\">l</a>\n</body></html>";

    fn signature(
        tag: &str,
        id: Option<&str>,
        class: Option<&str>,
        index: usize,
        count: usize,
    ) -> Signature {
        Signature {
            tag: tag.to_owned(),
            id: id.map(str::to_owned),
            class: class.map(str::to_owned),
            index,
            count,
        }
    }

    #[test_case(signature("p", Some("x"), Some("a b"), 0, 1), Some((6, 3)) ; "skips_raw_text_and_comments")]
    #[test_case(signature("P", Some("x"), Some(" a b "), 0, 2), Some((6, 3)) ; "unique_in_the_source")]
    #[test_case(signature("p", None, Some("card"), 1, 3), Some((7, 23)) ; "by_place")]
    #[test_case(signature("p", None, Some("card"), 2, 3), Some((8, 1)) ; "multiline_tag")]
    #[test_case(signature("p", None, Some("card"), 1, 4), None ; "counts_disagree")]
    #[test_case(signature("a", None, Some("&"), 0, 1), Some((11, 1)) ; "quoted_gt_and_entities")]
    #[test_case(signature("div", None, None, 0, 1), None ; "absent")]
    fn a_parsed_element_is_found_in_its_source(signature: Signature, expected: Option<(u32, u32)>) {
        assert_eq!(locate(PAGE, &signature), expected);
    }
}
