//! Grid text: rows on lines, cells split by tabs, or by commas when the text has no tab. A cell
//! in double quotes may hold the separator, line breaks and doubled quotes. A cell starting with
//! `=` is a formula, and the separators inside its parentheses or string literals stay in it.

use std::iter::Peekable;
use std::mem;
use std::str::Chars;

use super::{MAX_GRID_BYTES, SheetError};

const TAB: char = '\t';
const COMMA: char = ',';
const UNCLOSED: &str = "a quoted cell needs its closing quote";
const QUOTE: char = '"';
const FORMULA: char = '=';
const OPEN: char = '(';
const CLOSE: char = ')';

/// The rows of `text`, each the cells' text as a user would type it.
pub fn parse(text: &str) -> Result<Vec<Vec<String>>, SheetError> {
    if text.len() > MAX_GRID_BYTES {
        return Err(SheetError::TooLarge {
            what: "the grid text",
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
    while let Some(&char) = chars.peek() {
        if char == '\n' || char == separator {
            break;
        }
        cell.push(char);
        chars.next();
    }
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
    cell.trim_matches(' ').to_owned()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn rows(rows: &[&[&str]]) -> Vec<Vec<String>> {
        rows.iter()
            .map(|row| row.iter().map(|cell| (*cell).to_owned()).collect())
            .collect()
    }

    #[test_case("Item,Cost\nRent,1200", &[&["Item", "Cost"], &["Rent", "1200"]] ; "commas")]
    #[test_case("Item\tCost\nRent\t1,200", &[&["Item", "Cost"], &["Rent", "1,200"]] ; "tabs_keep_commas")]
    #[test_case("a,b\r\nc,d\n", &[&["a", "b"], &["c", "d"]] ; "crlf_and_trailing_newline")]
    #[test_case("\"Rent, office\",1200", &[&["Rent, office", "1200"]] ; "quoted_separator")]
    #[test_case("\"say \"\"hi\"\"\",x", &[&["say \"hi\"", "x"]] ; "doubled_quotes")]
    #[test_case("\"two\nlines\",x", &[&["two\nlines", "x"]] ; "quoted_line_break")]
    #[test_case("Total,=SUM(B2,B3),=IF(A1=\"a,b\",1,2)", &[&["Total", "=SUM(B2,B3)", "=IF(A1=\"a,b\",1,2)"]] ; "formula_commas")]
    #[test_case("a,,c", &[&["a", "", "c"]] ; "empty_cell")]
    #[test_case(" Item , Cost ", &[&["Item", "Cost"]] ; "spaces_trimmed")]
    #[test_case("'0042,x", &[&["'0042", "x"]] ; "quote_prefix_kept")]
    fn grid_text_splits_into_cells(text: &str, expected: &[&[&str]]) {
        assert_eq!(parse(text).unwrap(), rows(expected));
    }

    #[test]
    fn an_unclosed_quote_is_refused() {
        assert_eq!(
            parse("\"open,x"),
            Err(SheetError::Grid(UNCLOSED.to_owned()))
        );
    }

    #[test]
    fn grid_text_is_bounded() {
        let text = "x".repeat(MAX_GRID_BYTES + 1);
        assert!(matches!(parse(&text), Err(SheetError::TooLarge { .. })));
    }
}
