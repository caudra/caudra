//! The JQL the integration sends. User text only ever enters inside one
//! string literal, escaped twice: once for the text search that reads it,
//! where reserved characters are operators, and once for the JQL literal
//! around it, so it can neither close the literal nor add a clause.

/// Open issues assigned to the connected account, recently updated first.
pub(super) const ASSIGNED: &str =
    "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC";
const TEXT_START: &str = "text ~ \"";
const TEXT_END: &str = "\" ORDER BY updated DESC";
/// What the text search reads as syntax rather than as text.
const SEARCH_RESERVED: &[char] = &[
    '+', '-', '&', '|', '!', '(', ')', '{', '}', '[', ']', '^', '~', '*', '?', ':', '\\', '/', '"',
];
const ESCAPE: char = '\\';
const QUOTE: char = '"';
const SPACE: char = ' ';
const KEY_SEPARATOR: char = '-';
const KEY_PUNCTUATION: char = '_';

/// Every issue whose summary, description or comments hold `text`.
pub(super) fn text_search(text: &str) -> String {
    let mut literal = String::with_capacity(text.len() * 2);
    for char in text.chars() {
        if char.is_control() {
            literal.push(SPACE);
            continue;
        }
        if SEARCH_RESERVED.contains(&char) {
            push_literal(&mut literal, ESCAPE);
        }
        push_literal(&mut literal, char);
    }
    format!("{TEXT_START}{literal}{TEXT_END}")
}

fn push_literal(literal: &mut String, char: char) {
    if char == ESCAPE || char == QUOTE {
        literal.push(ESCAPE);
    }
    literal.push(char);
}

/// `text` as an issue key such as `PROJ-12`, uppercased, when it has that
/// shape: a letter, then letters, digits or `_`, a `-`, and a number.
pub(super) fn issue_key(text: &str) -> Option<String> {
    let key = text.trim().to_ascii_uppercase();
    let (project, number) = key.rsplit_once(KEY_SEPARATOR)?;
    let mut project_chars = project.chars();
    let project_valid = project_chars
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
        && project.len() > 1
        && project_chars.all(|char| {
            char.is_ascii_uppercase() || char.is_ascii_digit() || char == KEY_PUNCTUATION
        });
    let number_valid = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
    (project_valid && number_valid).then_some(key)
}
