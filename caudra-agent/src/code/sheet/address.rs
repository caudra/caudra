//! A1 addresses: `Q1!B3`, `'Q1 2026'!A1:C9`, a bare `B3`, or a sheet name alone.

use std::borrow::Cow;

use ironcalc::base::expressions::utils::{column_to_number, number_to_column};

use super::SheetError;

const SHEET_SEPARATOR: char = '!';
const RANGE_SEPARATOR: char = ':';
const QUOTE: char = '\'';
const ELLIPSIS: char = '…';
const MAX_ROW: i32 = 1_048_576;
/// The longest sheet name an address takes and output shows whole: Google Sheets' limit. Excel
/// stops at 31, but IronCalc opens a longer name that another program wrote.
pub const MAX_SHEET_NAME_CHARS: usize = 100;
const NOT_A_CELL: &str = "expected a column and a row, such as B3";
const UNCLOSED_QUOTE: &str = "a quoted sheet name needs its closing quote";
const EMPTY: &str = "it is empty";
const REVERSED: &str = "a range runs from its top-left cell to its bottom-right one";

/// A rectangle of cells, 1-based and inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rect {
    pub top: i32,
    pub left: i32,
    pub bottom: i32,
    pub right: i32,
}

impl Rect {
    pub fn cell(row: i32, column: i32) -> Self {
        Self {
            top: row,
            left: column,
            bottom: row,
            right: column,
        }
    }

    pub fn cells(&self) -> u64 {
        let height = u64::try_from(self.bottom - self.top + 1).unwrap_or(0);
        let width = u64::try_from(self.right - self.left + 1).unwrap_or(0);
        height * width
    }

    /// The smallest rectangle holding both.
    pub fn union(self, other: Self) -> Self {
        Self {
            top: self.top.min(other.top),
            left: self.left.min(other.left),
            bottom: self.bottom.max(other.bottom),
            right: self.right.max(other.right),
        }
    }

    pub fn a1(&self) -> String {
        let top_left = cell_a1(self.top, self.left);
        match self.top == self.bottom && self.left == self.right {
            true => top_left,
            false => format!(
                "{top_left}{RANGE_SEPARATOR}{}",
                cell_a1(self.bottom, self.right)
            ),
        }
    }
}

/// An address as written: the sheet when it names one, and the cells when it names any.
#[derive(Debug, PartialEq, Eq)]
pub struct Address {
    pub sheet: Option<String>,
    pub rect: Option<Rect>,
}

impl Address {
    pub fn parse(text: &str) -> Result<Self, SheetError> {
        let invalid = |reason: &'static str| SheetError::Address {
            text: text.to_owned(),
            reason: reason.into(),
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(invalid(EMPTY));
        }
        let (sheet, cells) = match trimmed.strip_prefix(QUOTE) {
            Some(quoted) => {
                let (name, rest) = split_quoted(quoted).ok_or_else(|| invalid(UNCLOSED_QUOTE))?;
                let cells = match rest.strip_prefix(SHEET_SEPARATOR) {
                    Some(cells) => Some(cells).filter(|cells| !cells.is_empty()),
                    None if rest.is_empty() => None,
                    None => return Err(invalid(NOT_A_CELL)),
                };
                (Some(name), cells)
            }
            None => match trimmed.rsplit_once(SHEET_SEPARATOR) {
                Some((name, cells)) => (
                    Some(name.to_owned()),
                    Some(cells).filter(|cells| !cells.is_empty()),
                ),
                None if parse_rect(trimmed).is_some() => (None, Some(trimmed)),
                None => (Some(trimmed.to_owned()), None),
            },
        };
        if sheet
            .as_ref()
            .is_some_and(|sheet| sheet.chars().count() > MAX_SHEET_NAME_CHARS)
        {
            return Err(SheetError::Address {
                text: text.to_owned(),
                reason: long_sheet_name().into(),
            });
        }
        let rect = cells
            .map(|cells| parse_rect(cells).ok_or_else(|| invalid(NOT_A_CELL)))
            .transpose()?;
        if rect.is_some_and(|rect| rect.top > rect.bottom || rect.left > rect.right) {
            return Err(invalid(REVERSED));
        }
        Ok(Self { sheet, rect })
    }
}

/// Why a sheet name past [`MAX_SHEET_NAME_CHARS`] is refused.
fn long_sheet_name() -> String {
    format!(
        "a sheet name in an address holds at most {MAX_SHEET_NAME_CHARS} characters. Output cuts a longer name and ends it in {ELLIPSIS}"
    )
}

/// The name up to its closing quote, with doubled quotes undone, and what follows it.
fn split_quoted(quoted: &str) -> Option<(String, &str)> {
    let mut name = String::new();
    let mut chars = quoted.char_indices().peekable();
    while let Some((index, char)) = chars.next() {
        if char != QUOTE {
            name.push(char);
            continue;
        }
        match chars.peek() {
            Some((_, QUOTE)) => {
                name.push(QUOTE);
                chars.next();
            }
            _ => return Some((name, &quoted[index + QUOTE.len_utf8()..])),
        }
    }
    None
}

fn parse_rect(text: &str) -> Option<Rect> {
    let (start, end) = text.split_once(RANGE_SEPARATOR).unwrap_or((text, text));
    let (top, left) = parse_cell(start)?;
    let (bottom, right) = parse_cell(end)?;
    Some(Rect {
        top,
        left,
        bottom,
        right,
    })
}

fn parse_cell(text: &str) -> Option<(i32, i32)> {
    let text = text.trim().replace('$', "").to_ascii_uppercase();
    let split = text.find(|char: char| char.is_ascii_digit())?;
    let (letters, digits) = text.split_at(split);
    let column = column_to_number(letters).ok()?;
    let row: i32 = digits.parse().ok()?;
    (1..=MAX_ROW).contains(&row).then_some((row, column))
}

pub fn cell_a1(row: i32, column: i32) -> String {
    format!("{}{row}", number_to_column(column).unwrap_or_default())
}

/// `Q1!B3`, with the sheet as [`sheet_prefix`] writes it.
pub fn qualified(sheet: &str, rect: &Rect) -> String {
    format!("{}{SHEET_SEPARATOR}{}", sheet_prefix(sheet), rect.a1())
}

/// The sheet as an address names it, quoted when its name needs it, and cut as [`shown_sheet`]
/// cuts it.
pub fn sheet_prefix(sheet: &str) -> String {
    let sheet = shown_sheet(sheet);
    match is_plain(&sheet) {
        true => sheet.into_owned(),
        false => format!("{QUOTE}{}{QUOTE}", sheet.replace(QUOTE, "''")),
    }
}

/// Whether an address names the sheet `name` without quotes.
pub fn is_plain(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && name
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '.')
}

/// Whether `a` and `b` name one sheet, as IronCalc tells sheet names apart: by their Unicode
/// uppercase.
pub fn same_sheet(a: &str, b: &str) -> bool {
    a.chars()
        .flat_map(char::to_uppercase)
        .eq(b.chars().flat_map(char::to_uppercase))
}

/// A sheet's name as output shows it: whole up to [`MAX_SHEET_NAME_CHARS`], and past that cut
/// and ending in an ellipsis, so an address refuses the cut name.
pub fn shown_sheet(name: &str) -> Cow<'_, str> {
    match name.char_indices().nth(MAX_SHEET_NAME_CHARS) {
        None => Cow::Borrowed(name),
        Some((end, _)) => Cow::Owned(format!("{}{ELLIPSIS}", &name[..end])),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const SHEET: &str = "Q1";

    fn rect(top: i32, left: i32, bottom: i32, right: i32) -> Option<Rect> {
        Some(Rect {
            top,
            left,
            bottom,
            right,
        })
    }

    /// A sheet name `past` characters longer than [`MAX_SHEET_NAME_CHARS`], with a quote that an
    /// address doubles.
    fn long_name(past: usize) -> String {
        let quoted = "Bob's ";
        format!(
            "{quoted}{}",
            "Q".repeat(MAX_SHEET_NAME_CHARS + past - quoted.len())
        )
    }

    /// `name`'s first cell as output shows it.
    fn shown(name: &str) -> String {
        qualified(name, &Rect::cell(1, 1))
    }

    #[test_case("Q1!B3", Some(SHEET), rect(3, 2, 3, 2) ; "sheet_and_cell")]
    #[test_case("Q1!A1:C9", Some(SHEET), rect(1, 1, 9, 3) ; "sheet_and_range")]
    #[test_case("b3", None, rect(3, 2, 3, 2) ; "bare_cell_any_case")]
    #[test_case("$A$1:$B$2", None, rect(1, 1, 2, 2) ; "absolute")]
    #[test_case("Q1!", Some(SHEET), None ; "sheet_alone")]
    #[test_case("Summary", Some("Summary"), None ; "a_name_that_is_no_cell")]
    #[test_case("Q1", None, rect(1, 17, 1, 17) ; "a_name_that_is_a_cell")]
    #[test_case("'Q1 2026'!A1", Some("Q1 2026"), rect(1, 1, 1, 1) ; "quoted_sheet")]
    #[test_case("'Bob''s'!A1", Some("Bob's"), rect(1, 1, 1, 1) ; "doubled_quote")]
    #[test_case("'Q1 2026'", Some("Q1 2026"), None ; "quoted_sheet_alone")]
    #[test_case(&shown(&long_name(0)), Some(long_name(0).as_str()), rect(1, 1, 1, 1) ; "a_sheet_name_output_shows_whole")]
    fn an_address_names_its_sheet_and_cells(text: &str, sheet: Option<&str>, rect: Option<Rect>) {
        let address = Address::parse(text).unwrap();
        assert_eq!(address.sheet.as_deref(), sheet);
        assert_eq!(address.rect, rect);
    }

    #[test_case("", EMPTY ; "empty")]
    #[test_case("Q1!7B", NOT_A_CELL ; "not_a_cell")]
    #[test_case("'Q1!A1", UNCLOSED_QUOTE ; "unclosed")]
    #[test_case("Q1!C9:A1", REVERSED ; "reversed")]
    #[test_case("Q1!A0", NOT_A_CELL ; "row_zero")]
    #[test_case(&shown(&long_name(1)), &long_sheet_name() ; "a_sheet_name_output_cuts")]
    fn a_bad_address_says_why(text: &str, reason: &str) {
        let Err(SheetError::Address { reason: given, .. }) = Address::parse(text) else {
            panic!("{text} parsed");
        };
        assert_eq!(given, reason);
    }

    #[test_case("Q1", "Q1!B3" ; "plain")]
    #[test_case("Q1 2026", "'Q1 2026'!B3" ; "space")]
    #[test_case("Bob's", "'Bob''s'!B3" ; "quote")]
    #[test_case("2026", "'2026'!B3" ; "digit_first")]
    fn a_qualified_address_quotes_names_that_need_it(sheet: &str, expected: &str) {
        assert_eq!(qualified(sheet, &Rect::cell(3, 2)), expected);
    }
}
