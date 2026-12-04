//! What the tests of a builtin skill read from its Markdown: fenced blocks, and the calls to a
//! `code` module the text names.

const FENCE: &str = "```";
/// Characters that, right before `pdf.` or `typst.`, make it part of a file name or a word
/// rather than a call, as in `report.pdf` or `"pdf"`.
const NOT_A_CALL_BEFORE: &str = "._-/\"";
const OPEN_CALL: char = '(';
const CLOSE_CALL: char = ')';
const OPEN_OBJECT: char = '{';
const CLOSE_OBJECT: char = '}';
const OPEN_LIST: char = '[';
const CLOSE_LIST: char = ']';
const QUOTES: &str = "\"'`";
const KEY_END: char = ':';
const ENTRY_END: char = ',';

/// Every fenced block of `text`, as the line that opens it and its body, or the opening line of
/// a block that never closes.
pub(crate) fn every_block(text: &str) -> Result<Vec<(&str, String)>, String> {
    let mut blocks = Vec::new();
    let mut open: Option<(&str, Vec<&str>)> = None;
    for line in text.lines().map(str::trim_end) {
        match open.as_mut() {
            Some((fence, lines)) if line == FENCE => {
                blocks.push((*fence, lines.join("\n")));
                open = None;
            }
            Some((_, lines)) => lines.push(line),
            None if line.starts_with(FENCE) => open = Some((line, Vec::new())),
            None => {}
        }
    }
    match open {
        Some((fence, _)) => Err(format!("{fence} never closes")),
        None => Ok(blocks),
    }
}

/// The fenced blocks of `text` that open with one of `fences`, each a document on its own.
pub(crate) fn fenced_blocks(text: &str, fences: &[&str]) -> Vec<String> {
    every_block(text)
        .unwrap()
        .into_iter()
        .filter(|(fence, _)| fences.contains(fence))
        .map(|(_, block)| block)
        .collect()
}

/// Each `<module>.<member>` that `text` names, with the keys of the options object a call to it
/// passes: `pdf.text(path, { pages: 1, blocks })` gives `("text", ["pages", "blocks"])`.
pub(crate) fn calls<'a>(text: &'a str, module: &str) -> Vec<(&'a str, Vec<&'a str>)> {
    let prefix = format!("{module}.");
    text.match_indices(&prefix)
        .filter(|(at, _)| {
            text[..*at].chars().next_back().is_none_or(|before| {
                !before.is_alphanumeric() && !NOT_A_CALL_BEFORE.contains(before)
            })
        })
        .map(|(at, _)| {
            let rest = &text[at + prefix.len()..];
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            let keys = rest[end..]
                .strip_prefix(OPEN_CALL)
                .map(option_keys)
                .unwrap_or_default();
            (&rest[..end], keys)
        })
        .collect()
}

/// The keys of the objects passed directly in the arguments that open `arguments`, up to the
/// parenthesis that closes the call, whether written `key: value` or as the shorthand `key`.
fn option_keys(arguments: &str) -> Vec<&str> {
    let (mut parentheses, mut braces, mut lists, mut quote) = (1, 0, 0, None);
    let mut entry = None;
    let mut keys = Vec::new();
    for (at, c) in arguments.char_indices() {
        let top = parentheses == 1 && braces == 1 && lists == 0;
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (Some(_), _) => {}
            (None, _) if QUOTES.contains(c) => quote = Some(c),
            (None, OPEN_CALL) => parentheses += 1,
            (None, CLOSE_CALL) if parentheses == 1 => break,
            (None, CLOSE_CALL) => parentheses -= 1,
            (None, OPEN_LIST) => lists += 1,
            (None, CLOSE_LIST) => lists -= 1,
            (None, OPEN_OBJECT) => {
                braces += 1;
                if parentheses == 1 && braces == 1 && lists == 0 {
                    entry = Some(at + 1);
                }
            }
            (None, ENTRY_END | CLOSE_OBJECT) if top => {
                keys.extend(
                    entry
                        .take()
                        .and_then(|start| shorthand(&arguments[start..at])),
                );
                if c == ENTRY_END {
                    entry = Some(at + 1);
                } else {
                    braces -= 1;
                }
            }
            (None, CLOSE_OBJECT) => braces -= 1,
            (None, KEY_END) if top => {
                keys.extend(entry.take().map(|start| {
                    arguments[start..at]
                        .trim()
                        .trim_matches(|c| QUOTES.contains(c))
                }));
            }
            (None, _) => {}
        }
    }
    keys
}

/// The key of an object entry written as the shorthand `key`, and `None` for a spread or an
/// empty entry after a trailing comma.
fn shorthand(entry: &str) -> Option<&str> {
    let entry = entry.trim();
    (!entry.is_empty() && entry.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(entry)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{calls, every_block};

    const MODULE: &str = "drawing";
    const UNCLOSED: &str = "```js\nawait drawing.slides(deck);\n";

    #[test_case("drawing.render(deck, { slides: [3, 4], step: 0 })", &["slides", "step"]; "written_out")]
    #[test_case("drawing.render(deck, { slides, step, theme })", &["slides", "step", "theme"]; "shorthand")]
    #[test_case("drawing.export(deck, { ...base, \"to\": `a, b.pdf`, notes: x ? 1 : 2 })", &["to", "notes"]; "spread_quoted_and_ternary")]
    #[test_case("drawing.render(deck, { theme: pick({ dark: true }), })", &["theme"]; "nested_object_and_trailing_comma")]
    fn option_keys_cover_every_way_to_write_an_entry(text: &str, expected: &[&str]) {
        assert_eq!(calls(text, MODULE)[0].1, expected);
    }

    #[test]
    fn a_block_that_never_closes_is_an_error() {
        assert!(every_block(UNCLOSED).is_err());
    }
}
