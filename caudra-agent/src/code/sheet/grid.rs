//! Grid text: rows on lines, cells split by tabs, or by commas when the text has no tab. One tab
//! anywhere, even inside a quoted cell or a formula, splits every row by tabs. Spaces around a
//! cell are dropped. A cell that starts with a double quote may hold the separator, line breaks
//! and doubled quotes, and text after its closing quote joins it. A cell starting with `=` is a
//! formula, and the separators inside its parentheses or string literals stay in it.
//! `testdata/sheet-grid-cases.json` holds the cases this parser and the web's preview both check.

use std::iter::Peekable;
use std::mem;
use std::str::Chars;

use super::{MAX_GRID_BYTES, SheetError};

const TAB: char = '\t';
const COMMA: char = ',';
const SPACE: char = ' ';
const UNCLOSED: &str = "a quoted cell needs its closing quote";
const QUOTE: char = '"';
const FORMULA: char = '=';
const OPEN: char = '(';
const CLOSE: char = ')';

/// The rows of `text`, each the cells' text as a user would type it.
pub fn parse(text: &str) -> Result<Vec<Vec<String>>, SheetError> {
    if text.len() > MAX_GRID_BYTES {
        return Err(SheetError::TooLarge {
            what: "the grid text".into(),
            size: text.len() as u64,
            limit: MAX_GRID_BYTES as u64,
        });
    }
    let text = text.replace("\r\n", "\n");
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let separator = if text.contains(TAB) { TAB } else { COMMA };
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if_eq(&SPACE).is_some() {}
        row.push(match chars.peek() {
            Some(&QUOTE) => {
                chars.next();
                quoted(&mut chars, separator)?
            }
            _ => unquoted(&mut chars, separator),
        });
        match chars.next() {
            None => break,
            Some('\n') => rows.push(mem::take(&mut row)),
            Some(_) => {}
        }
    }
    rows.push(row);
    Ok(rows)
}

fn quoted(chars: &mut Peekable<Chars>, separator: char) -> Result<String, SheetError> {
    let mut cell = String::new();
    loop {
        match chars.next() {
            None => {
                return Err(SheetError::Grid(UNCLOSED.to_owned()));
            }
            Some(QUOTE) if chars.peek() == Some(&QUOTE) => {
                cell.push(QUOTE);
                chars.next();
            }
            Some(QUOTE) => break,
            Some(char) => cell.push(char),
        }
    }
    let mut after = String::new();
    while let Some(&char) = chars.peek() {
        if char == '\n' || char == separator {
            break;
        }
        after.push(char);
        chars.next();
    }
    cell.push_str(after.trim_end_matches(SPACE));
    Ok(cell)
}

fn unquoted(chars: &mut Peekable<Chars>, separator: char) -> String {
    let mut cell = String::new();
    let formula = chars.peek() == Some(&FORMULA);
    let mut depth = 0usize;
    let mut in_string = false;
    while let Some(&char) = chars.peek() {
        let nested = formula && (depth > 0 || in_string);
        if char == '\n' || (char == separator && !nested) {
            break;
        }
        if formula {
            match char {
                QUOTE => in_string = !in_string,
                OPEN if !in_string => depth += 1,
                CLOSE if !in_string => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        cell.push(char);
        chars.next();
    }
    cell.trim_end_matches(SPACE).to_owned()
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    /// Shared with the web's parser in `caudra-serve/web`, which shows a write's cells while the
    /// model still types it, so the cells it shows are the cells the write makes.
    const SHARED_CASES: &str = include_str!("../../../testdata/sheet-grid-cases.json");

    #[derive(Deserialize)]
    struct GridCase {
        name: String,
        text: String,
        /// The cells, or none for a grid that ends inside a quoted cell.
        rows: Option<Vec<Vec<String>>>,
    }

    #[test]
    fn every_shared_case_splits_as_the_web_splits_it() {
        let cases: Vec<GridCase> = serde_json::from_str(SHARED_CASES).unwrap();
        for case in cases {
            let expected = case
                .rows
                .ok_or_else(|| SheetError::Grid(UNCLOSED.to_owned()));
            assert_eq!(parse(&case.text), expected, "{}", case.name);
        }
    }

    #[test]
    fn grid_text_is_bounded() {
        let text = "x".repeat(MAX_GRID_BYTES + 1);
        assert!(matches!(parse(&text), Err(SheetError::TooLarge { .. })));
    }
}
