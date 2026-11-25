//! Excel's limits on one formula, checked before IronCalc parses it. Its parser recurses on every
//! parenthesis and brace without a bound of its own, and a chain of operators builds a tree as
//! deep as the chain, which evaluating, printing and dropping it walk recursively.
//!
//! The count follows IronCalc's lexer: a parenthesis or brace inside a string literal or a quoted
//! sheet name is text, and inside the brackets of a table reference a `'` escapes the next
//! character. A scan that strays from the lexer only ever counts more, never less.

use std::borrow::Cow;
use std::fmt::Display;

use quick_xml::events::{BytesEnd, BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use super::SheetError;

/// The most characters a formula may hold, as in Excel.
pub const MAX_FORMULA_CHARS: usize = 8_192;
/// The most levels of parentheses and braces a formula may nest, as in Excel.
pub const MAX_FORMULA_NESTING: usize = 64;
const FORMULA_START: char = '=';
const STRING_QUOTE: char = '"';
const NAME_QUOTE: char = '\'';
/// The elements of a workbook's XML whose text IronCalc parses as a formula: a cell's `f`, which
/// an x14 conditional format's `xm:f` shares the local name of, a conditional format's `formula`,
/// and a `definedName`.
const FORMULA_ELEMENTS: &[&str] = &["f", "formula", DEFINED_NAME];
const DEFINED_NAME: &str = "definedName";
const NAME_ATTRIBUTE: &str = "name";
const CELL_ELEMENT: &str = "c";
const CELL_REFERENCE: &str = "r";
/// A conditional format's threshold, whose `val` is a formula when its `type` says so.
const THRESHOLD_ELEMENT: &str = "cfvo";
const THRESHOLD_TYPE: &str = "type";
const THRESHOLD_FORMULA: &str = "formula";
const THRESHOLD_VALUE: &str = "val";

/// A limit a formula passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Excess {
    Length,
    Nesting,
}

impl Excess {
    /// The refusal of the formula in `at`, such as `Q1!B3`.
    pub fn at(self, at: String) -> SheetError {
        match self {
            Self::Length => SheetError::FormulaTooLong(at),
            Self::Nesting => SheetError::FormulaTooDeep(at),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum State {
    #[default]
    Plain,
    Quoted(char),
    /// A quote that closes the text unless another one follows.
    Closing(char),
    /// The character a `'` escapes inside table brackets.
    Escaped,
}

/// One formula, read a piece at a time as an XML part hands its text over.
#[derive(Debug, Default)]
pub struct FormulaScan {
    chars: usize,
    depth: usize,
    brackets: usize,
    state: State,
}

impl FormulaScan {
    pub fn feed(&mut self, text: &str) -> Result<(), Excess> {
        for char in text.chars() {
            self.chars += 1;
            if self.chars > MAX_FORMULA_CHARS {
                return Err(Excess::Length);
            }
            self.step(char)?;
        }
        Ok(())
    }

    fn step(&mut self, char: char) -> Result<(), Excess> {
        match self.state {
            State::Quoted(quote) => {
                if char == quote {
                    self.state = State::Closing(quote);
                }
                return Ok(());
            }
            State::Closing(quote) if char == quote => {
                self.state = State::Quoted(quote);
                return Ok(());
            }
            State::Escaped => {
                self.state = State::Plain;
                return Ok(());
            }
            State::Closing(_) | State::Plain => self.state = State::Plain,
        }
        match char {
            '(' | '{' => {
                self.depth += 1;
                if self.depth > MAX_FORMULA_NESTING {
                    return Err(Excess::Nesting);
                }
            }
            ')' | '}' => self.depth = self.depth.saturating_sub(1),
            '[' => self.brackets += 1,
            ']' => self.brackets = self.brackets.saturating_sub(1),
            NAME_QUOTE if self.brackets > 0 => self.state = State::Escaped,
            STRING_QUOTE | NAME_QUOTE if self.brackets == 0 => self.state = State::Quoted(char),
            _ => {}
        }
        Ok(())
    }
}

/// Refuses a formula, without its leading `=`, past either limit.
pub fn check(formula: &str) -> Result<(), Excess> {
    FormulaScan::default().feed(formula)
}

/// Refuses text typed into the cell `at` when it is a formula past either limit.
pub fn check_typed(text: &str, at: impl FnOnce() -> String) -> Result<(), SheetError> {
    match text.strip_prefix(FORMULA_START) {
        Some(formula) => check(formula).map_err(|excess| excess.at(at())),
        None => Ok(()),
    }
}

/// The formula an element of an XML part holds as its text, scanned as the text comes.
struct Held {
    /// The depth of the element, whose own text is the formula.
    depth: usize,
    /// The name a `definedName` gives.
    name: Option<String>,
    scan: FormulaScan,
}

/// Where a scan of one XML part is.
struct PartScan<'a> {
    part: &'a str,
    depth: usize,
    /// The reference of the cell open, such as `B3`.
    cell: Option<String>,
    held: Option<Held>,
}

/// Refuses the first formula of the XML part named `part` past either limit, read as IronCalc
/// reads it before it parses any: a cell's, a conditional format's or a defined name's. Hands
/// `seen` every element the part opens, for what else its caller looks for in the same pass.
pub fn check_part(
    part: &str,
    markup: &[u8],
    mut seen: impl FnMut(&BytesStart),
) -> Result<(), SheetError> {
    let mut scan = PartScan {
        part,
        depth: 0,
        cell: None,
        held: None,
    };
    let mut reader = Reader::from_reader(markup);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader
            .read_event_into(&mut buffer)
            .map_err(|error| scan.unreadable(error))?
        {
            Event::Eof => return Ok(()),
            Event::Start(element) => {
                seen(&element);
                scan.open(&element)?;
            }
            Event::Empty(element) => {
                seen(&element);
                scan.threshold(&element)?;
            }
            Event::End(element) => scan.close(&element),
            Event::Text(text) => scan.text(&text.xml_content(XmlVersion::Implicit1_0))?,
            Event::CData(data) => scan.text(&data.xml_content(XmlVersion::Implicit1_0))?,
            Event::GeneralRef(reference) => {
                let text = scan.resolved(&reference)?;
                scan.text(&text)?;
            }
            _ => {}
        }
    }
}

impl PartScan<'_> {
    fn open(&mut self, element: &BytesStart) -> Result<(), SheetError> {
        self.depth += 1;
        let local = element.local_name();
        let local = local.as_ref();
        if local == CELL_ELEMENT {
            self.cell = self
                .attribute(element, CELL_REFERENCE)?
                .map(Cow::into_owned);
        }
        if self.held.is_none() && FORMULA_ELEMENTS.contains(&local) {
            let name = match local == DEFINED_NAME {
                true => self
                    .attribute(element, NAME_ATTRIBUTE)?
                    .map(Cow::into_owned),
                false => None,
            };
            self.held = Some(Held {
                depth: self.depth,
                name,
                scan: FormulaScan::default(),
            });
        }
        self.threshold(element)
    }

    fn close(&mut self, element: &BytesEnd) {
        if self
            .held
            .as_ref()
            .is_some_and(|held| held.depth == self.depth)
        {
            self.held = None;
        }
        if element.local_name().as_ref() == CELL_ELEMENT {
            self.cell = None;
        }
        self.depth = self.depth.saturating_sub(1);
    }

    /// Text of the element open, part of the formula it holds when it holds one.
    fn text(&mut self, text: &str) -> Result<(), SheetError> {
        let Some(held) = self.held.as_mut().filter(|held| held.depth == self.depth) else {
            return Ok(());
        };
        held.scan.feed(text).map_err(|excess| {
            excess.at(match (&held.name, &self.cell) {
                (Some(name), _) => format!("the defined name {name}"),
                (None, Some(cell)) => format!("cell {cell} of {}", self.part),
                (None, None) => self.part.to_owned(),
            })
        })
    }

    /// Refuses a conditional format's threshold whose formula passes either limit.
    fn threshold(&self, element: &BytesStart) -> Result<(), SheetError> {
        if element.local_name().as_ref() != THRESHOLD_ELEMENT
            || self.attribute(element, THRESHOLD_TYPE)?.as_deref() != Some(THRESHOLD_FORMULA)
        {
            return Ok(());
        }
        match self.attribute(element, THRESHOLD_VALUE)? {
            Some(formula) => check(&formula).map_err(|excess| excess.at(self.part.to_owned())),
            None => Ok(()),
        }
    }

    /// The value of the attribute `key`, normalized as IronCalc reads it.
    fn attribute<'e>(
        &self,
        element: &'e BytesStart,
        key: &str,
    ) -> Result<Option<Cow<'e, str>>, SheetError> {
        element
            .try_get_attribute(key)
            .map_err(|error| self.unreadable(error))?
            .map(|attribute| {
                attribute
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(|error| self.unreadable(error))
            })
            .transpose()
    }

    /// The text an entity or a character reference stands for.
    fn resolved(&self, reference: &BytesRef) -> Result<Cow<'static, str>, SheetError> {
        if let Some(character) = reference
            .resolve_char_ref()
            .map_err(|error| self.unreadable(error))?
        {
            return Ok(Cow::Owned(character.to_string()));
        }
        quick_xml::escape::resolve_predefined_entity(reference)
            .map(Cow::Borrowed)
            .ok_or_else(|| self.unreadable(format!("unknown entity &{};", &**reference)))
    }

    fn unreadable(&self, error: impl Display) -> SheetError {
        SheetError::Archive(format!("{}: {error}", self.part))
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const CELL: &str = "Q1!B3";

    fn nested(levels: usize, open: &str, close: &str) -> String {
        format!("{}1{}", open.repeat(levels), close.repeat(levels))
    }

    #[test_case(&nested(MAX_FORMULA_NESTING, "(", ")"), Ok(()) ; "parentheses_at_the_limit")]
    #[test_case(&nested(MAX_FORMULA_NESTING + 1, "(", ")"), Err(Excess::Nesting) ; "parentheses_past_the_limit")]
    #[test_case(&nested(MAX_FORMULA_NESTING + 1, "SUM(", ")"), Err(Excess::Nesting) ; "function_calls_past_the_limit")]
    #[test_case(&nested(MAX_FORMULA_NESTING + 1, "{", "}"), Err(Excess::Nesting) ; "braces_past_the_limit")]
    #[test_case(&format!("{}1{}", "({".repeat(33), "})".repeat(33)), Err(Excess::Nesting) ; "parentheses_and_braces_together")]
    #[test_case(&"(1)+".repeat(MAX_FORMULA_NESTING + 1), Ok(()) ; "levels_side_by_side")]
    #[test_case(&format!("\"{}\"", "(".repeat(MAX_FORMULA_NESTING + 1)), Ok(()) ; "parentheses_in_a_string")]
    #[test_case(&format!("\"a\"\"{}\"", "(".repeat(MAX_FORMULA_NESTING + 1)), Ok(()) ; "a_doubled_quote_stays_in_the_string")]
    #[test_case(&format!("\"a\"&{}", "(".repeat(MAX_FORMULA_NESTING + 1)), Err(Excess::Nesting) ; "a_closed_string")]
    #[test_case(&format!("'Bob''s {}'!A1", "(".repeat(MAX_FORMULA_NESTING + 1)), Ok(()) ; "parentheses_in_a_quoted_name")]
    #[test_case(&format!("'Q1'!A1+{}", "(".repeat(MAX_FORMULA_NESTING + 1)), Err(Excess::Nesting) ; "a_closed_quoted_name")]
    #[test_case(&format!("T[a'b]+{}1+'x'!A1", "(".repeat(MAX_FORMULA_NESTING + 1)), Err(Excess::Nesting) ; "a_quote_escaping_in_table_brackets")]
    #[test_case(&format!("T[[a']],[b]]+\"{}\"", "(".repeat(MAX_FORMULA_NESTING + 1)), Ok(()) ; "brackets_closed_before_a_string")]
    #[test_case(&"1".repeat(MAX_FORMULA_CHARS), Ok(()) ; "length_at_the_limit")]
    #[test_case(&"1".repeat(MAX_FORMULA_CHARS + 1), Err(Excess::Length) ; "length_past_the_limit")]
    #[test_case(&"é".repeat(MAX_FORMULA_CHARS), Ok(()) ; "length_counts_characters")]
    #[test_case(&format!("\"{}\"", "x".repeat(MAX_FORMULA_CHARS)), Err(Excess::Length) ; "length_counts_strings")]
    fn a_formula_is_held_to_excel_limits(formula: &str, expected: Result<(), Excess>) {
        assert_eq!(check(formula), expected);
    }

    #[test]
    fn pieces_count_as_one_formula() {
        let formula = nested(MAX_FORMULA_NESTING + 1, "(", ")");
        let mut scan = FormulaScan::default();
        let result = formula
            .split_inclusive('(')
            .try_for_each(|piece| scan.feed(piece));
        assert_eq!(result, Err(Excess::Nesting));
    }

    #[test]
    fn a_doubled_quote_split_between_pieces_stays_in_the_string() {
        let mut scan = FormulaScan::default();
        scan.feed("\"a\"").unwrap();
        scan.feed("\"(").unwrap();
        assert_eq!(scan.feed(&")".repeat(2)), Ok(()));
        assert_eq!(
            scan.feed(&format!("\"&{}", "(".repeat(MAX_FORMULA_NESTING + 1))),
            Err(Excess::Nesting)
        );
    }

    const WORKSHEET: &str = "xl/worksheets/sheet1.xml";
    const WORKBOOK: &str = "xl/workbook.xml";
    const IN_CELL: &str = "cell B3 of xl/worksheets/sheet1.xml";
    const IN_NAME: &str = "the defined name Total";

    fn deep() -> String {
        "(".repeat(MAX_FORMULA_NESTING + 1)
    }

    fn long() -> String {
        "1".repeat(MAX_FORMULA_CHARS + 1)
    }

    fn worksheet(cells: &str) -> String {
        format!("<worksheet><sheetData><row r=\"3\">{cells}</row></sheetData></worksheet>")
    }

    #[test_case(WORKSHEET, &worksheet("<c r=\"B3\"><f>SUM(A1:A2)</f><v>3</v></c>"), Ok(()) ; "a_formula_within_the_limits")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\" t=\"str\"><v>{}</v></c>", deep())), Ok(()) ; "a_value_is_not_a_formula")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f>{}</f></c>", deep())), Err(SheetError::FormulaTooDeep(IN_CELL.to_owned())) ; "a_cell_formula_too_deep")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f t=\"shared\" si=\"0\">{}</f></c>", long())), Err(SheetError::FormulaTooLong(IN_CELL.to_owned())) ; "a_shared_formula_too_long")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f>{}</f></c>", "&#40;".repeat(MAX_FORMULA_NESTING + 1))), Err(SheetError::FormulaTooDeep(IN_CELL.to_owned())) ; "character_references_count")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f>{}&amp;{}</f></c>", "(".repeat(MAX_FORMULA_NESTING - 1), "((")), Err(SheetError::FormulaTooDeep(IN_CELL.to_owned())) ; "text_around_an_entity_is_one_formula")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f><![CDATA[{}]]></f></c>", deep())), Err(SheetError::FormulaTooDeep(IN_CELL.to_owned())) ; "character_data")]
    #[test_case(WORKSHEET, &format!("<worksheet><conditionalFormatting><cfRule type=\"expression\"><formula>{}</formula></cfRule></conditionalFormatting></worksheet>", deep()), Err(SheetError::FormulaTooDeep(WORKSHEET.to_owned())) ; "a_conditional_format")]
    #[test_case(WORKSHEET, &format!("<worksheet><extLst><ext><x14:cfRule><xm:f>{}</xm:f></x14:cfRule></ext></extLst></worksheet>", long()), Err(SheetError::FormulaTooLong(WORKSHEET.to_owned())) ; "an_extended_conditional_format")]
    #[test_case(WORKSHEET, &format!("<worksheet><cfRule type=\"colorScale\"><colorScale><cfvo type=\"formula\" val=\"{}\"/></colorScale></cfRule></worksheet>", deep()), Err(SheetError::FormulaTooDeep(WORKSHEET.to_owned())) ; "a_threshold_formula")]
    #[test_case(WORKSHEET, &format!("<worksheet><cfRule type=\"colorScale\"><colorScale><cfvo type=\"num\" val=\"{}\"/></colorScale></cfRule></worksheet>", deep()), Ok(()) ; "a_threshold_number")]
    #[test_case(WORKBOOK, &format!("<workbook><definedNames><definedName name=\"Total\">{}</definedName></definedNames></workbook>", deep()), Err(SheetError::FormulaTooDeep(IN_NAME.to_owned())) ; "a_defined_name")]
    fn a_part_is_refused_at_its_first_formula_past_the_limits(
        part: &str,
        markup: &str,
        expected: Result<(), SheetError>,
    ) {
        assert_eq!(check_part(part, markup.as_bytes(), |_| {}), expected);
    }

    #[test_case("=1+1", Ok(()) ; "a_formula_within_the_limits")]
    #[test_case(&format!("={}", "1".repeat(MAX_FORMULA_CHARS)), Ok(()) ; "the_equals_sign_is_not_counted")]
    #[test_case(&format!("'{}", "(".repeat(MAX_FORMULA_NESTING + 1)), Ok(()) ; "text_kept_as_typed")]
    #[test_case(&format!("={}", "(".repeat(MAX_FORMULA_NESTING + 1)), Err(SheetError::FormulaTooDeep(CELL.to_owned())) ; "a_formula_too_deep")]
    #[test_case(&format!("={}", "1".repeat(MAX_FORMULA_CHARS + 1)), Err(SheetError::FormulaTooLong(CELL.to_owned())) ; "a_formula_too_long")]
    fn typed_text_names_the_cell_of_a_refused_formula(
        text: &str,
        expected: Result<(), SheetError>,
    ) {
        assert_eq!(check_typed(text, || CELL.to_owned()), expected);
    }
}
