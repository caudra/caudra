//! Excel's limits on one formula, checked before IronCalc parses it. Its parser recurses on every
//! parenthesis and brace without a bound of its own, and a chain of operators builds a tree as
//! deep as the chain, which evaluating, printing and dropping it walk recursively.
//!
//! The count follows IronCalc's lexer: a parenthesis or brace is text inside a string literal, a
//! quoted sheet name, or the brackets a table reference such as `Sales[Cost (USD)]` opens right
//! after its name, where a `'` escapes the next character. A scan that strays from the lexer only
//! ever counts more, never less. The quotes around a sheet name count too, as text holds them.
//! IronCalc also adds them where the text left them out, writing `Q1!B3` as `'Q1'!B3`, so its own
//! form counts none, and a save checks the formulas it writes.

use std::borrow::Cow;
use std::fmt::Display;
use std::mem;

use quick_xml::XmlVersion;
use quick_xml::events::{BytesEnd, BytesRef, BytesStart, Event};

use super::archive::Markup;
use super::{SheetError, named};

/// The most characters a formula may hold, as in Excel.
pub const MAX_FORMULA_CHARS: usize = 8_192;
/// The most levels of parentheses and braces a formula may nest, as in Excel.
pub const MAX_FORMULA_NESTING: usize = 64;
pub const FORMULA_START: char = '=';
const IN_DEFINED_NAME: &str = "the defined name";
const IN_CONDITIONAL_FORMAT: &str = "a conditional format of sheet";
/// The signs IronCalc reads typed text after as a formula, sign included, unless it is a number.
const SIGNS: [char; 2] = ['+', '-'];
const STRING_QUOTE: char = '"';
const NAME_QUOTE: char = '\'';
const TABLE_OPEN: char = '[';
const TABLE_CLOSE: char = ']';
const IMPLICIT_INTERSECTION: char = '@';
/// What IronCalc's own form of a formula holds where the text it came from may not.
const ADDED: [char; 4] = [IMPLICIT_INTERSECTION, NAME_QUOTE, '(', ')'];
/// What IronCalc prints in a number beside its digits, as in `1.5e300`.
const NUMBER_MARKS: [char; 2] = ['.', 'e'];
const ROW: char = 'R';
const COLUMN: char = 'C';
const NEGATIVE: char = '-';
/// The longest R1C1 reference IronCalc writes, `R[-1048575]C[-16383]`.
const LONGEST_REFERENCE: usize = 20;
const NESTED_FORMULA: &str = "a formula element inside another";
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
    /// The refusal of the formula in `at`, such as `Q1!B3`, as prose shows it.
    pub fn at(self, at: String) -> SheetError {
        match self {
            Self::Length => SheetError::FormulaTooLong(at),
            Self::Nesting => SheetError::FormulaTooDeep(at),
        }
    }
}

/// How a formula is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Form {
    /// As a file holds it and a user types it, with A1 references.
    #[default]
    A1,
    /// As IronCalc keeps a cell's formula once loaded, which can run longer than the text it came
    /// from: with R1C1 references, where `B3` can run to `R[-997]C[-98]`, numbers in all their
    /// digits, `1E+15` as `1000000000000000`, an `@` wherever a range meets one cell, quotes
    /// around a sheet name that also names a cell, `Q1!B3` as `'Q1'!R[2]C[1]`, parentheses
    /// around what a power raises, `2^2^2` as `(2^2)^2`, and a table's column, `T[C]`, as the
    /// range it covers, named with the table's sheet when that is another. Each reference and
    /// number counts as one character, and each `@`, parenthesis and quote around a sheet name as
    /// none, but the name of a table's sheet counts in full, so this form can count more than the
    /// text it came from. An open counts each formula's length as its file holds it. It may nest
    /// deeper.
    Engine,
}

#[derive(Clone, Copy, Debug, Default)]
enum State {
    #[default]
    Plain,
    Quoted(char),
    /// A quote that closes the text unless another one follows.
    Closing(char),
    /// Just inside the `[` a table reference opens.
    Table,
    /// In a column name of a table reference: in the outer brackets, or in `nested` ones such as
    /// those of `T[[#Data],[Sales]]`.
    Column {
        nested: bool,
    },
    /// The character a `'` escapes in a column name.
    Escaped {
        nested: bool,
    },
    /// Between the nested brackets of a table reference.
    Parts,
}

/// A name, reference or number of a formula in the engine form, brackets included.
#[derive(Debug, Default)]
struct Word {
    chars: usize,
    /// Its text while it is short enough to be an R1C1 reference.
    text: String,
    /// Whether it is a number as IronCalc prints one: a digit, then digits and [`NUMBER_MARKS`].
    number: bool,
}

impl Word {
    fn push(&mut self, char: char) {
        self.number = match self.chars {
            0 => char.is_ascii_digit(),
            _ => self.number && (char.is_ascii_digit() || NUMBER_MARKS.contains(&char)),
        };
        self.chars += 1;
        match self.chars <= LONGEST_REFERENCE {
            true => self.text.push(char),
            false => self.text.clear(),
        }
    }
}

/// One formula, read a piece at a time as an XML part hands its text over.
#[derive(Debug, Default)]
pub struct FormulaScan {
    form: Form,
    /// Whether the scan holds the formula to the nesting limit alone, however long it runs.
    nesting_only: bool,
    chars: usize,
    depth: usize,
    state: State,
    /// Whether the last character outside quotes and brackets can end a name, as a `[` right
    /// after one opens a table reference.
    named: bool,
    /// In the engine form, the word being read, counted once it ends.
    word: Word,
}

impl FormulaScan {
    pub fn new(form: Form) -> Self {
        Self {
            form,
            ..Self::default()
        }
    }

    /// Reads the next piece. In the engine form, [`FormulaScan::end_word`] counts the word a
    /// formula ends on.
    pub fn feed(&mut self, text: &str) -> Result<(), Excess> {
        text.chars().try_for_each(|char| self.step(char))
    }

    /// Counts the word being read: as one character when it is an R1C1 reference or a number.
    pub fn end_word(&mut self) -> Result<(), Excess> {
        let chars = match self.word.number || reference(&self.word.text) {
            true => 1,
            false => self.word.chars,
        };
        self.word.chars = 0;
        self.word.number = false;
        self.word.text.clear();
        self.count(chars)
    }

    fn step(&mut self, char: char) -> Result<(), Excess> {
        if self.form == Form::Engine && self.in_word(char) {
            self.word.push(char);
            return self.read(char).map(drop);
        }
        self.end_word()?;
        match self.read(char)? {
            true => self.count(1),
            false => Ok(()),
        }
    }

    fn count(&mut self, chars: usize) -> Result<(), Excess> {
        self.chars += chars;
        match self.chars > MAX_FORMULA_CHARS && !self.nesting_only {
            true => Err(Excess::Length),
            false => Ok(()),
        }
    }

    fn in_word(&self, char: char) -> bool {
        match self.state {
            State::Table | State::Column { .. } | State::Escaped { .. } | State::Parts => true,
            State::Plain | State::Closing(_) => {
                name_char(char) || (char == TABLE_OPEN && self.named)
            }
            State::Quoted(_) => false,
        }
    }

    /// Moves the scan past `char`, answering whether it counts toward the length.
    fn read(&mut self, char: char) -> Result<bool, Excess> {
        let closing = matches!(self.state, State::Quoted(quote) if char == quote);
        self.state = match self.state {
            State::Quoted(quote) if char == quote => State::Closing(quote),
            State::Quoted(quote) => State::Quoted(quote),
            State::Closing(quote) if char == quote => State::Quoted(quote),
            State::Table if char == TABLE_OPEN => State::Column { nested: true },
            State::Table => column(char, false),
            State::Column { nested } => column(char, nested),
            State::Escaped { nested } => State::Column { nested },
            State::Parts => parts(char),
            State::Closing(_) | State::Plain => return self.plain(char),
        };
        Ok(!closing || self.counts(char))
    }

    /// Reads `char` outside quotes and brackets.
    fn plain(&mut self, char: char) -> Result<bool, Excess> {
        self.state = State::Plain;
        let named = mem::replace(&mut self.named, name_char(char));
        match char {
            '(' | '{' => {
                self.depth += 1;
                if self.depth > MAX_FORMULA_NESTING {
                    return Err(Excess::Nesting);
                }
            }
            ')' | '}' => self.depth = self.depth.saturating_sub(1),
            TABLE_OPEN if named => self.state = State::Table,
            STRING_QUOTE | NAME_QUOTE => self.state = State::Quoted(char),
            _ => {}
        }
        Ok(self.counts(char))
    }

    /// Whether `char` counts toward the length outside a word: in the engine form, none of
    /// [`ADDED`] does.
    fn counts(&self, char: char) -> bool {
        self.form == Form::A1 || !ADDED.contains(&char)
    }
}

/// Whether IronCalc's lexer reads `char` as part of a name.
fn name_char(char: char) -> bool {
    char.is_alphanumeric() || matches!(char, '_' | '.')
}

/// Where a column name's `char` leaves a table reference.
fn column(char: char, nested: bool) -> State {
    match char {
        NAME_QUOTE => State::Escaped { nested },
        TABLE_CLOSE if nested => State::Parts,
        TABLE_CLOSE => State::Plain,
        _ => State::Column { nested },
    }
}

/// Where `char` between nested brackets leaves a table reference.
fn parts(char: char) -> State {
    match char {
        TABLE_OPEN => State::Column { nested: true },
        TABLE_CLOSE => State::Plain,
        _ => State::Parts,
    }
}

/// Whether `word` is an R1C1 reference as IronCalc writes one: `R` and `C`, each followed by a
/// number or by an offset in brackets, such as `R[-2]C3`.
fn reference(word: &str) -> bool {
    fn number(text: &str) -> Option<&str> {
        let (digits, rest) = match text.strip_prefix(TABLE_OPEN) {
            Some(offset) => {
                let (offset, rest) = offset.split_once(TABLE_CLOSE)?;
                (offset.strip_prefix(NEGATIVE).unwrap_or(offset), rest)
            }
            None => text.split_at(
                text.find(|char: char| !char.is_ascii_digit())
                    .unwrap_or(text.len()),
            ),
        };
        (!digits.is_empty() && digits.chars().all(|char| char.is_ascii_digit())).then_some(rest)
    }
    word.strip_prefix(ROW)
        .and_then(number)
        .and_then(|rest| rest.strip_prefix(COLUMN))
        .and_then(number)
        .is_some_and(str::is_empty)
}

/// Where the formula of the defined name `name` is, as prose shows it.
pub fn in_defined_name(name: &str) -> String {
    format!("{IN_DEFINED_NAME} {}", named(name))
}

/// Where the formula of a conditional format of the sheet `sheet` is, as prose shows it.
pub fn in_conditional_format(sheet: &str) -> String {
    format!("{IN_CONDITIONAL_FORMAT} {}", named(sheet))
}

/// Refuses a formula in `form`, without its leading `=`, past either limit.
pub fn check(formula: &str, form: Form) -> Result<(), Excess> {
    let mut scan = FormulaScan::new(form);
    scan.feed(formula)?;
    scan.end_word()
}

/// Refuses a formula, without its leading `=`, nesting past Excel's limit, however long it runs.
pub fn check_nesting(formula: &str) -> Result<(), Excess> {
    FormulaScan {
        nesting_only: true,
        ..FormulaScan::default()
    }
    .feed(formula)
}

/// Refuses text typed into the cell `at` when IronCalc reads it as a formula past either limit:
/// what follows a leading `=`, or the whole text when it starts with a sign that no
/// [`finite_number`] follows.
pub fn check_typed(text: &str, at: impl FnOnce() -> String) -> Result<(), SheetError> {
    let signed_formula = text
        .strip_prefix(SIGNS)
        .is_some_and(|rest| !finite_number(rest));
    let formula = match text.strip_prefix(FORMULA_START) {
        Some(formula) => formula,
        None if signed_formula => text,
        None => return Ok(()),
    };
    check(formula, Form::A1).map_err(|excess| excess.at(named(&at())))
}

/// Whether `text`, trimmed, parses as a finite `f64`, the first way IronCalc reads a number.
/// IronCalc also reads grouped digits, percentages, currencies, dates and times as numbers.
/// [`check_typed`] checks those as formulas, which may refuse a number but never lets a formula
/// through.
fn finite_number(text: &str) -> bool {
    text.trim().parse::<f64>().is_ok_and(f64::is_finite)
}

/// `=` and `term` summed as often as fits, then a number, in exactly as many characters as the
/// limit lets in as typed and as a file holds it.
#[cfg(any(test, debug_assertions))]
pub fn at_the_limit(term: &str) -> String {
    let terms = (MAX_FORMULA_CHARS - 1) / (term.len() + 1);
    let digits = MAX_FORMULA_CHARS - terms * (term.len() + 1);
    format!("={}+{}", vec![term; terms].join("+"), "1".repeat(digits))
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
/// reads it before it parses any: a cell's, a conditional format's or a defined name's. A formula
/// element inside another is refused too, as IronCalc would take the inner one's text, and so is
/// markup [`Markup`] refuses, which IronCalc reads otherwise than its names say. Hands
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
    let mut markup = Markup::new(markup);
    loop {
        match markup
            .next_event()
            .map_err(|error| scan.unreadable(error))?
        {
            Event::Eof => return Ok(()),
            Event::Start(element) => {
                seen(&element);
                scan.open(&element)?;
            }
            Event::Empty(element) => {
                seen(&element);
                scan.open(&element)?;
                scan.close(&element.to_end());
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
        if FORMULA_ELEMENTS.contains(&local) {
            if self.held.is_some() {
                return Err(self.unreadable(NESTED_FORMULA));
            }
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
                (Some(name), _) => in_defined_name(name),
                (None, Some(cell)) => format!("cell {} of {}", named(cell), named(self.part)),
                (None, None) => named(self.part),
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
            Some(formula) => {
                check(&formula, Form::A1).map_err(|excess| excess.at(named(self.part)))
            }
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
    #[test_case(&format!("SUM(T[{}])", "(".repeat(MAX_FORMULA_NESTING + 1)), Ok(()) ; "parentheses_in_a_column_name")]
    #[test_case(&format!("(T[a)]+{}1", "(".repeat(MAX_FORMULA_NESTING)), Err(Excess::Nesting) ; "a_column_name_closes_no_level")]
    #[test_case(&format!("(T[[#Data],[a)]]+{}1", "(".repeat(MAX_FORMULA_NESTING)), Err(Excess::Nesting) ; "a_nested_column_name_closes_no_level")]
    #[test_case(&format!("T[a[b]+{}1", deep()), Err(Excess::Nesting) ; "a_bracket_in_a_column_name_opens_nothing")]
    #[test_case(&format!("LAMBDA([{}x", deep()), Err(Excess::Nesting) ; "brackets_after_no_name_hold_a_formula")]
    #[test_case(&"1".repeat(MAX_FORMULA_CHARS), Ok(()) ; "length_at_the_limit")]
    #[test_case(&"1".repeat(MAX_FORMULA_CHARS + 1), Err(Excess::Length) ; "length_past_the_limit")]
    #[test_case(&"é".repeat(MAX_FORMULA_CHARS), Ok(()) ; "length_counts_characters")]
    #[test_case(&format!("\"{}\"", "x".repeat(MAX_FORMULA_CHARS)), Err(Excess::Length) ; "length_counts_strings")]
    #[test_case(&format!("'{}'!A1", "Q".repeat(MAX_FORMULA_CHARS - 5)), Ok(()) ; "a_quoted_sheet_name_at_the_limit")]
    #[test_case(&format!("'{}'!A1", "Q".repeat(MAX_FORMULA_CHARS - 4)), Err(Excess::Length) ; "the_quotes_of_a_sheet_name_are_counted")]
    #[test_case(&format!("'{}''s'!A1", "Q".repeat(MAX_FORMULA_CHARS - 7)), Err(Excess::Length) ; "a_doubled_quote_in_a_sheet_name_counts_twice")]
    fn a_formula_is_held_to_excel_limits(formula: &str, expected: Result<(), Excess>) {
        assert_eq!(check(formula, Form::A1), expected);
    }

    /// `B3` as IronCalc keeps it in a cell 997 rows down and 98 columns right of it.
    const R1C1_B3: &str = "R[-997]C[-98]";

    fn terms(term: &str, count: usize) -> String {
        vec![term; count].join("+")
    }

    #[test_case(&terms(R1C1_B3, MAX_FORMULA_CHARS / 2), Form::Engine, Ok(()) ; "a_reference_counts_as_one_character")]
    #[test_case(&terms(R1C1_B3, MAX_FORMULA_CHARS / 2), Form::A1, Err(Excess::Length) ; "a_reference_in_a1_counts_every_character")]
    #[test_case(&terms(R1C1_B3, MAX_FORMULA_CHARS / 2 + 1), Form::Engine, Err(Excess::Length) ; "references_past_the_limit")]
    #[test_case(&terms("R1C1", MAX_FORMULA_CHARS / 2), Form::Engine, Ok(()) ; "an_absolute_reference")]
    #[test_case(&terms(&format!("@{R1C1_B3}"), MAX_FORMULA_CHARS / 2), Form::Engine, Ok(()) ; "an_implicit_intersection_counts_nothing")]
    #[test_case(&terms(&format!("'Q1'!{R1C1_B3}"), MAX_FORMULA_CHARS / 5), Form::Engine, Ok(()) ; "the_quotes_around_a_sheet_name_count_as_none")]
    #[test_case(&terms(&format!("'Q1'!{R1C1_B3}"), MAX_FORMULA_CHARS / 5 + 1), Form::Engine, Err(Excess::Length) ; "a_sheet_name_counts_every_character")]
    #[test_case(&terms("'It''s'!R1C1", MAX_FORMULA_CHARS / 7), Form::Engine, Ok(()) ; "a_doubled_quote_in_a_sheet_name_counts_once")]
    #[test_case(&terms("'It''s'!R1C1", MAX_FORMULA_CHARS / 7 + 1), Form::Engine, Err(Excess::Length) ; "a_doubled_quote_in_a_sheet_name_counts")]
    #[test_case(&terms("(2^2)^2", MAX_FORMULA_CHARS / 6), Form::Engine, Ok(()) ; "parentheses_count_as_none")]
    #[test_case(&terms("(2^2)^2", MAX_FORMULA_CHARS / 6), Form::A1, Err(Excess::Length) ; "parentheses_in_a1_count")]
    #[test_case(&terms("1000000000000000", MAX_FORMULA_CHARS / 2), Form::Engine, Ok(()) ; "a_number_counts_as_one_character")]
    #[test_case(&terms("1.5e300", MAX_FORMULA_CHARS / 2), Form::Engine, Ok(()) ; "a_number_with_an_exponent")]
    #[test_case(&terms("1000000000000000", MAX_FORMULA_CHARS / 2 + 1), Form::Engine, Err(Excess::Length) ; "numbers_past_the_limit")]
    #[test_case(&terms("1x", MAX_FORMULA_CHARS / 2), Form::Engine, Err(Excess::Length) ; "a_digit_before_a_letter_counts_every_character")]
    #[test_case(&terms("R1C1X", MAX_FORMULA_CHARS / 5), Form::Engine, Err(Excess::Length) ; "a_name_counts_every_character")]
    #[test_case(&terms("R[1]", MAX_FORMULA_CHARS / 4), Form::Engine, Err(Excess::Length) ; "a_row_alone_counts_every_character")]
    #[test_case(&format!("{}1{}", "(".repeat(MAX_FORMULA_NESTING + 1), "^1)".repeat(MAX_FORMULA_NESTING + 1)), Form::Engine, Err(Excess::Nesting) ; "nesting_counts_alike")]
    fn the_engine_form_counts_no_more_than_any_text_it_came_from(
        formula: &str,
        form: Form,
        expected: Result<(), Excess>,
    ) {
        assert_eq!(check(formula, form), expected);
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

    fn inside_another(part: &str) -> SheetError {
        SheetError::Archive(format!("{part}: {NESTED_FORMULA}"))
    }

    #[test_case(WORKSHEET, &worksheet("<c r=\"B3\"><f>SUM(A1:A2)</f><v>3</v></c>"), Ok(()) ; "a_formula_within_the_limits")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\" t=\"str\"><v>{}</v></c>", deep())), Ok(()) ; "a_value_is_not_a_formula")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f>{}</f></c>", deep())), Err(SheetError::FormulaTooDeep(IN_CELL.to_owned())) ; "a_cell_formula_too_deep")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f t=\"shared\" si=\"0\">{}</f></c>", long())), Err(SheetError::FormulaTooLong(IN_CELL.to_owned())) ; "a_shared_formula_too_long")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f>{}</f></c>", "&#40;".repeat(MAX_FORMULA_NESTING + 1))), Err(SheetError::FormulaTooDeep(IN_CELL.to_owned())) ; "character_references_count")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f>{}&amp;{}</f></c>", "(".repeat(MAX_FORMULA_NESTING - 1), "((")), Err(SheetError::FormulaTooDeep(IN_CELL.to_owned())) ; "text_around_an_entity_is_one_formula")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f><![CDATA[{}]]></f></c>", deep())), Err(SheetError::FormulaTooDeep(IN_CELL.to_owned())) ; "character_data")]
    #[test_case(WORKSHEET, &format!("<worksheet><conditionalFormatting><cfRule type=\"expression\"><formula>{}</formula></cfRule></conditionalFormatting></worksheet>", deep()), Err(SheetError::FormulaTooDeep(WORKSHEET.to_owned())) ; "a_conditional_format")]
    #[test_case(WORKSHEET, &format!("<worksheet><extLst><ext xmlns:x14=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\" xmlns:xm=\"http://schemas.microsoft.com/office/excel/2006/main\"><x14:cfRule><xm:f>{}</xm:f></x14:cfRule></ext></extLst></worksheet>", long()), Err(SheetError::FormulaTooLong(WORKSHEET.to_owned())) ; "an_extended_conditional_format")]
    #[test_case(WORKSHEET, &format!("<worksheet><cfRule type=\"colorScale\"><colorScale><cfvo type=\"formula\" val=\"{}\"/></colorScale></cfRule></worksheet>", deep()), Err(SheetError::FormulaTooDeep(WORKSHEET.to_owned())) ; "a_threshold_formula")]
    #[test_case(WORKSHEET, &format!("<worksheet><cfRule type=\"colorScale\"><colorScale><cfvo type=\"num\" val=\"{}\"/></colorScale></cfRule></worksheet>", deep()), Ok(()) ; "a_threshold_number")]
    #[test_case(WORKBOOK, &format!("<workbook><definedNames><definedName name=\"Total\">{}</definedName></definedNames></workbook>", deep()), Err(SheetError::FormulaTooDeep(IN_NAME.to_owned())) ; "a_defined_name")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f>1<f>{}</f></f></c>", deep())), Err(inside_another(WORKSHEET)) ; "a_formula_inside_another")]
    #[test_case(WORKSHEET, &worksheet(&format!("<c r=\"B3\"><f>\"<f/>{}</f></c>", deep())), Err(inside_another(WORKSHEET)) ; "an_empty_formula_inside_another")]
    #[test_case(WORKBOOK, &format!("<workbook><definedName name=\"Total\">1<definedName name=\"Sum\">{}</definedName></definedName></workbook>", deep()), Err(inside_another(WORKBOOK)) ; "a_defined_name_inside_another")]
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
    #[test_case("-5", Ok(()) ; "a_negative_number")]
    #[test_case(&format!("-{}", deep()), Err(SheetError::FormulaTooDeep(CELL.to_owned())) ; "a_minus_starts_a_formula")]
    #[test_case(&format!("+{}", "1".repeat(MAX_FORMULA_CHARS)), Err(SheetError::FormulaTooLong(CELL.to_owned())) ; "a_plus_counts_in_the_formula_it_starts")]
    fn typed_text_names_the_cell_of_a_refused_formula(
        text: &str,
        expected: Result<(), SheetError>,
    ) {
        assert_eq!(check_typed(text, || CELL.to_owned()), expected);
    }
}
