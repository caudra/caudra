//! Every formula of a workbook as a save writes it. IronCalc's export writes a cell's formula from
//! the form it parsed, adding `_xlfn.` and `_xlpm.` prefixes, `_xlfn.SINGLE(` and
//! `_xlfn.ANCHORARRAY(`, quotes around sheet names that read as references and parentheses, and it
//! builds the formulas of some conditional formats from their range and text. A formula within
//! Excel's limits as typed and as a file holds it can thus be written past them, and the file the
//! save wrote refused. These checks count each formula as the bounds count that file, so a
//! workbook they pass saves.

use std::borrow::Cow;
use std::collections::HashMap;

use ironcalc::base::Model;
use ironcalc::base::cf_types::{CfRule, PeriodType, TextOperator};
use ironcalc::base::expressions::parser::Node;
use ironcalc::base::expressions::parser::new_parser_english;
use ironcalc::base::expressions::parser::stringify::{
    to_excel_array_formula_string, to_excel_string, to_rc_format,
};
use ironcalc::base::expressions::types::CellReferenceRC;
use ironcalc::base::types::{Cell, Worksheet};

use super::address::{Rect, qualified};
use super::book::rule_formulas;
use super::formula::{
    self, Excess, FORMULA_START, Form, MAX_FORMULA_CHARS, in_conditional_format, in_defined_name,
};
use super::{SheetError, named};

/// What a reference writes once it leaves the sheet.
const LEFT_SHEET: &str = "#REF!";
/// The most letters a column takes, as in `XFD`.
const COLUMN_LETTERS: usize = 3;
/// The most digits a row IronCalc computes takes.
const ROW_DIGITS: usize = i32::MAX.ilog10() as usize + 1;
/// The most characters a reference that moves with its cell writes from one cell beyond what it
/// writes from another where it stays on the sheet: more column letters and more row digits.
const MOVED_GROWTH: usize = COLUMN_LETTERS - 1 + ROW_DIGITS - 1;
/// What IronCalc's own form writes for each coordinate that moves with its cell, as in `R[-2]C3`.
const MOVING_COORDINATE: char = '[';
/// The character that starts the escapes IronCalc's export writes, `_xHHHH_`.
const ESCAPE_START: char = '_';
/// The first cell of a conditional format's range, as IronCalc's export reads it.
const DEFAULT_ANCHOR: &str = "A1";
const ABSOLUTE: char = '$';
const RANGE_SEPARATOR: char = ':';
const STRING_QUOTE: &str = "\"";
const DOUBLED_QUOTE: &str = "\"\"";
/// Monday of this week, as IronCalc's export writes it into the formulas of weeks.
const MONDAY: &str = "TODAY()-MOD(WEEKDAY(TODAY(),2)+6,7)";

/// Refuses the first formula of `model` that a save would write past Excel's limits: of a cell,
/// of a defined name or of a conditional format, naming where it is.
pub fn check(model: &Model) -> Result<(), SheetError> {
    check_cells(model)?;
    check_names(model)?;
    check_formats(model)
}

/// Refuses the formula of `sheet`'s cell at `row`, `column` when a save would write it past
/// Excel's limits, naming the cell.
pub fn check_cell(model: &Model, sheet: u32, row: i32, column: i32) -> Result<(), SheetError> {
    let Some((index, worksheet)) = usize::try_from(sheet)
        .ok()
        .and_then(|index| Some((index, model.workbook.worksheets.get(index)?)))
    else {
        return Ok(());
    };
    let Some((formula, array)) = worksheet
        .cell(row, column)
        .and_then(|cell| formula_of(&cell))
    else {
        return Ok(());
    };
    let Some(node) = parsed(model, index, formula) else {
        return Ok(());
    };
    let context = CellReferenceRC {
        sheet: worksheet.name.clone(),
        row,
        column,
    };
    counted(&written(node, &context, array), || {
        at(worksheet, row, column)
    })?;
    Ok(())
}

/// Refuses the first cell formula a save would write past Excel's limits. Only its references
/// change what a formula writes from one cell to another: each coordinate that moves with its cell
/// by at most [`MOVED_GROWTH`] characters while it stays on the sheet. So the other cells sharing
/// a formula are counted one by one only when that growth could take the count of its first cell
/// past the limit, or when a reference left the sheet there.
fn check_cells(model: &Model) -> Result<(), SheetError> {
    for (index, worksheet) in model.workbook.worksheets.iter().enumerate() {
        let mut context = CellReferenceRC {
            sheet: worksheet.name.clone(),
            row: 0,
            column: 0,
        };
        let mut count_each: HashMap<(i32, bool), bool> = HashMap::new();
        for (row, column, cell) in worksheet.sheet_data.cells() {
            let Some(key @ (formula, array)) = formula_of(&cell) else {
                continue;
            };
            if count_each.get(&key) == Some(&false) {
                continue;
            }
            let Some(node) = parsed(model, index, formula) else {
                continue;
            };
            context.row = row;
            context.column = column;
            let written = written(node, &context, array);
            let chars = counted(&written, || at(worksheet, row, column))?;
            count_each.entry(key).or_insert_with(|| {
                let moving = to_rc_format(node).matches(MOVING_COORDINATE).count();
                written.contains(LEFT_SHEET) || chars + MOVED_GROWTH * moving > MAX_FORMULA_CHARS
            });
        }
    }
    Ok(())
}

/// The formula a cell holds, and whether it is an array's: none for a cell without one.
fn formula_of(cell: &Cell) -> Option<(i32, bool)> {
    match *cell {
        Cell::CellFormula { f, .. } => Some((f, false)),
        Cell::ArrayFormula { f, .. } => Some((f, true)),
        Cell::EmptyCell { .. }
        | Cell::BooleanCell { .. }
        | Cell::NumberCell { .. }
        | Cell::ErrorCell { .. }
        | Cell::SharedString { .. }
        | Cell::SpillCell { .. } => None,
    }
}

/// IronCalc's parse of the formula `formula` of the sheet `sheet`.
fn parsed<'a>(model: &'a Model, sheet: usize, formula: i32) -> Option<&'a Node> {
    let (node, _) = model
        .parsed_formulas
        .get(sheet)?
        .get(usize::try_from(formula).ok()?)?;
    Some(node)
}

fn written(node: &Node, context: &CellReferenceRC, array: bool) -> String {
    match array {
        true => to_excel_array_formula_string(node, context),
        false => to_excel_string(node, context),
    }
}

fn at(worksheet: &Worksheet, row: i32, column: i32) -> String {
    named(&qualified(&worksheet.name, &Rect::cell(row, column)))
}

/// Refuses the first defined name whose formula a save would write past Excel's limits: parsed and
/// written again from the first sheet's `A1`, as IronCalc's export does.
fn check_names(model: &Model) -> Result<(), SheetError> {
    let workbook = &model.workbook;
    let Some(first) = workbook.worksheets.first() else {
        return Ok(());
    };
    if workbook.defined_names.is_empty() {
        return Ok(());
    }
    let sheets = workbook
        .worksheets
        .iter()
        .map(|worksheet| worksheet.name.clone())
        .collect();
    let mut parser = new_parser_english(
        sheets,
        workbook.get_defined_names_with_scope(),
        workbook.tables.clone(),
    );
    let context = CellReferenceRC {
        sheet: first.name.clone(),
        row: 1,
        column: 1,
    };
    for name in &workbook.defined_names {
        let body = name
            .formula
            .strip_prefix(FORMULA_START)
            .unwrap_or(&name.formula);
        let written = to_excel_string(&parser.parse(body, &context), &context);
        counted(&written, || in_defined_name(&name.name))?;
    }
    Ok(())
}

/// Refuses the first conditional format whose formula a save would write past Excel's limits.
fn check_formats(model: &Model) -> Result<(), SheetError> {
    for worksheet in &model.workbook.worksheets {
        for format in &worksheet.conditional_formatting {
            for written in rule_written(&format.range, &format.cf_rule) {
                counted(&written, || in_conditional_format(&worksheet.name))?;
            }
        }
    }
    Ok(())
}

/// The formulas IronCalc's export writes for a conditional format of `range`: an expression's
/// without its `=`, those of rules on text, dates, blanks and errors built on the first cell of the
/// range, and the rest as the rule holds them.
fn rule_written<'a>(range: &str, rule: &'a CfRule) -> Vec<Cow<'a, str>> {
    let range = range.replace(ABSOLUTE, "");
    let anchor = range
        .split_whitespace()
        .next()
        .and_then(|first| first.split(RANGE_SEPARATOR).next())
        .unwrap_or(DEFAULT_ANCHOR);
    let built = match rule {
        CfRule::Formula { formula, .. } => {
            let formula = formula.trim();
            return vec![Cow::Borrowed(
                formula.strip_prefix(FORMULA_START).unwrap_or(formula),
            )];
        }
        CfRule::Text {
            operator, value, ..
        } => text_formula(anchor, operator, value),
        CfRule::TimePeriod {
            time_period,
            date1,
            date2,
            ..
        } => match period_formula(anchor, time_period, date1.as_deref(), date2.as_deref()) {
            Some(formula) => formula,
            None => return Vec::new(),
        },
        CfRule::Blanks { .. } => format!("LEN(TRIM({anchor}))=0"),
        CfRule::NotBlanks { .. } => format!("LEN(TRIM({anchor}))>0"),
        CfRule::Errors { .. } => format!("ISERROR({anchor})"),
        CfRule::NoErrors { .. } => format!("NOT(ISERROR({anchor}))"),
        CfRule::CellIs { .. }
        | CfRule::ColorScale { .. }
        | CfRule::IconSet { .. }
        | CfRule::IconRating { .. }
        | CfRule::DataBar { .. }
        | CfRule::DuplicateValues { .. }
        | CfRule::UniqueValues { .. }
        | CfRule::AboveAverage { .. }
        | CfRule::BelowAverage { .. }
        | CfRule::Top10 { .. }
        | CfRule::Bottom10 { .. } => {
            return rule_formulas(rule).into_iter().map(Cow::Borrowed).collect();
        }
    };
    vec![Cow::Owned(built)]
}

/// The formula IronCalc's export writes for a rule on the text of `anchor`.
fn text_formula(anchor: &str, operator: &TextOperator, value: &str) -> String {
    let value = value.replace(STRING_QUOTE, DOUBLED_QUOTE);
    match operator {
        TextOperator::Contains => format!(r#"NOT(ISERROR(SEARCH("{value}",{anchor})))"#),
        TextOperator::DoesNotContain => format!(r#"ISERROR(SEARCH("{value}",{anchor}))"#),
        TextOperator::BeginsWith => format!(r#"LEFT({anchor},LEN("{value}"))="{value}""#),
        TextOperator::EndsWith => format!(r#"RIGHT({anchor},LEN("{value}"))="{value}""#),
        TextOperator::Equals => format!(r#"{anchor}="{value}""#),
    }
}

/// The formula IronCalc's export writes for a rule on the date in `anchor`: none for a span
/// missing either of its dates, which the export leaves out.
fn period_formula(
    anchor: &str,
    period: &PeriodType,
    first: Option<&str>,
    last: Option<&str>,
) -> Option<String> {
    let day = format!("FLOOR({anchor},1)");
    Some(match period {
        PeriodType::Between | PeriodType::NotBetween => {
            let between = format!(
                r#"AND({anchor}>=DATEVALUE("{}"),{anchor}<=DATEVALUE("{}"))"#,
                first?, last?
            );
            match period {
                PeriodType::NotBetween => format!("NOT({between})"),
                _ => between,
            }
        }
        PeriodType::Yesterday => format!("{day}=TODAY()-1"),
        PeriodType::Today => format!("{day}=TODAY()"),
        PeriodType::Tomorrow => format!("{day}=TODAY()+1"),
        PeriodType::Last7Days => format!("AND(TODAY()-7<{day},{day}<=TODAY())"),
        PeriodType::Next7Days => format!("AND({day}>=TODAY(),{day}<=TODAY()+6)"),
        PeriodType::LastWeek => format!("AND({day}>={MONDAY}-7,{day}<={MONDAY}-1)"),
        PeriodType::ThisWeek => format!("AND({day}>={MONDAY},{day}<={MONDAY}+6)"),
        PeriodType::NextWeek => format!("AND({day}>={MONDAY}+7,{day}<={MONDAY}+13)"),
        PeriodType::LastMonth => format!(
            "AND(MONTH({anchor})=IF(MONTH(TODAY())=1,12,MONTH(TODAY())-1),YEAR({anchor})=IF(MONTH(TODAY())=1,YEAR(TODAY())-1,YEAR(TODAY())))"
        ),
        PeriodType::ThisMonth => {
            format!("AND(MONTH({anchor})=MONTH(TODAY()),YEAR({anchor})=YEAR(TODAY()))")
        }
        PeriodType::NextMonth => format!(
            "AND(MONTH({anchor})=IF(MONTH(TODAY())=12,1,MONTH(TODAY())+1),YEAR({anchor})=IF(MONTH(TODAY())=12,YEAR(TODAY())+1,YEAR(TODAY())))"
        ),
        PeriodType::LastYear => format!("YEAR({anchor})=YEAR(TODAY())-1"),
        PeriodType::ThisYear => format!("YEAR({anchor})=YEAR(TODAY())"),
        PeriodType::NextYear => format!("YEAR({anchor})=YEAR(TODAY())+1"),
    })
}

/// The characters of `formula` as the bounds count them in a saved part, once refused as the
/// formula of `at` past either of Excel's limits there.
fn counted(formula: &str, at: impl FnOnce() -> String) -> Result<usize, SheetError> {
    let saved = saved(formula);
    let chars = saved.chars().count();
    formula::check(&saved, Form::A1).map_err(|excess| match excess {
        Excess::Length => SheetError::FormulaWrittenTooLong { at: at(), chars },
        Excess::Nesting => SheetError::FormulaTooDeep(at()),
    })?;
    Ok(chars)
}

/// `formula` as a saved part holds it once its XML is read: IronCalc's export writes each
/// character XML 1.0 forbids, and each `_` that starts text reading as such an escape, as the
/// seven characters `_xHHHH_`.
fn saved(formula: &str) -> Cow<'_, str> {
    let escaped = |index: usize, char: char| {
        matches!(char, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}')
            || (char == ESCAPE_START && reads_as_escape(&formula.as_bytes()[index..]))
    };
    if !formula
        .char_indices()
        .any(|(index, char)| escaped(index, char))
    {
        return Cow::Borrowed(formula);
    }
    let mut text = String::with_capacity(formula.len());
    for (index, char) in formula.char_indices() {
        match escaped(index, char) {
            true => text.push_str(&format!("_x{:04X}_", u32::from(char))),
            false => text.push(char),
        }
    }
    Cow::Owned(text)
}

fn reads_as_escape(bytes: &[u8]) -> bool {
    matches!(bytes, [b'_', b'x', a, b, c, d, b'_', ..] if [a, b, c, d].iter().all(|digit| digit.is_ascii_hexdigit()))
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use ironcalc::base::cf_types::ConditionalFormatting;
    use ironcalc::base::types::DefinedName;
    use test_case::test_case;

    use super::*;
    use crate::code::sheet::book::{Book, CellInput};
    use crate::code::sheet::formula::MAX_FORMULA_NESTING;

    const SHEET: &str = "Q1";
    /// The longest sheet name, which a reference quotes.
    const LONG_SHEET: &str = "Totals of the second quarter 26";
    /// `Q1!B3` and a `+` as a save writes them, `'Q1'!B3+`, one more than as the file holds them.
    const WRITTEN_TERM_CHARS: usize = 8;
    /// The terms of `Q1!B3` the file holds within the limit, which a save writes past it.
    const TERMS: usize = MAX_FORMULA_CHARS / (WRITTEN_TERM_CHARS - 1);
    const NAME: &str = "costs";
    const RANGE: &str = "A1:A9";
    /// What a rule on text that begins with a value writes beside that value, which it writes
    /// twice: `LEFT(A1,LEN(""))=""`.
    const BEGINS_WITH_CHARS: usize = 19;
    /// The longest value such a rule writes within the limit.
    const LONGEST_BEGINNING: usize = (MAX_FORMULA_CHARS - BEGINS_WITH_CHARS) / 2;
    /// A row whose number takes six more digits than row 1.
    const FAR_ROW: i32 = 1_000_000;
    const SHARED_TERMS: usize = 1_000;
    const OFF_SHEET_TERMS: usize = 300;
    /// Text a save writes with its underscore escaped, as `_x005F_x0041_`.
    const ESCAPE_LOOKALIKE: &str = "_x0041_";
    /// What escaping that underscore adds.
    const ESCAPE_GROWTH: usize = 6;

    fn book(sheets: &[&str]) -> Book {
        Book::create(&sheets.iter().map(ToString::to_string).collect::<Vec<_>>()).unwrap()
    }

    fn sum(term: &str, count: usize) -> String {
        format!("={}", vec![term; count].join("+"))
    }

    fn formatted(book: &mut Book, cf_rule: CfRule) {
        book.model().workbook.worksheets[0]
            .conditional_formatting
            .push(ConditionalFormatting {
                range: RANGE.to_owned(),
                cf_rule,
                priority: 1,
            });
    }

    #[test]
    fn a_defined_name_a_save_writes_past_the_limit_is_refused() {
        let mut book = book(&[SHEET]);
        book.model().workbook.defined_names.push(DefinedName {
            name: NAME.to_owned(),
            formula: vec![format!("{SHEET}!B3"); TERMS].join("+"),
            sheet_id: None,
        });
        assert_eq!(
            check(book.model()),
            Err(SheetError::FormulaWrittenTooLong {
                at: in_defined_name(NAME),
                chars: TERMS * WRITTEN_TERM_CHARS - 1,
            })
        );
    }

    #[test_case(&"x".repeat(LONGEST_BEGINNING), true ; "a_value_within_the_limit")]
    #[test_case(&"x".repeat(LONGEST_BEGINNING + 1), false ; "a_value_past_the_limit")]
    #[test_case(&"\"".repeat(LONGEST_BEGINNING / 2 + 1), false ; "quotes_written_twice")]
    fn a_rule_on_text_counts_the_formula_a_save_builds_for_it(value: &str, saves: bool) {
        let mut book = book(&[SHEET]);
        formatted(
            &mut book,
            CfRule::Text {
                operator: TextOperator::BeginsWith,
                value: value.to_owned(),
                dxf_id: 0,
                stop_if_true: false,
            },
        );
        let checked = check(book.model());
        match saves {
            true => assert_eq!(checked, Ok(())),
            false => assert!(
                matches!(&checked, Err(SheetError::FormulaWrittenTooLong { at, .. }) if *at == in_conditional_format(SHEET)),
                "{checked:?}"
            ),
        }
    }

    #[test]
    fn a_conditional_format_nesting_past_the_limit_is_refused_as_too_deep() {
        let mut book = book(&[SHEET]);
        let levels = MAX_FORMULA_NESTING + 1;
        formatted(
            &mut book,
            CfRule::Formula {
                formula: format!("={}1{}", "(".repeat(levels), ")".repeat(levels)),
                dxf_id: 0,
                stop_if_true: false,
            },
        );
        assert_eq!(
            check(book.model()),
            Err(SheetError::FormulaTooDeep(in_conditional_format(SHEET)))
        );
    }

    /// A formula typed in A1 and in a far row of the same column is one IronCalc keeps once. Each
    /// of its references writes six more digits in the far row, past the limit there alone.
    #[test]
    fn a_formula_cells_share_is_counted_in_each_cell_its_references_could_take_past_the_limit() {
        let mut book = book(&[SHEET]);
        book.set(0, 1, 1, &CellInput::Typed(sum("B1", SHARED_TERMS)))
            .unwrap();
        let far = format!("B{FAR_ROW}");
        book.set_unchecked(0, FAR_ROW, 1, &sum(&far, SHARED_TERMS))
            .unwrap();
        assert_eq!(
            check(book.model()),
            Err(SheetError::FormulaWrittenTooLong {
                at: format!("{SHEET}!A{FAR_ROW}"),
                chars: SHARED_TERMS * (far.len() + 1) - 1,
            })
        );
    }

    /// The formula of A2 in A1 too, where each of its references to the row above leaves the sheet
    /// and writes `#REF!`, far shorter than the quoted sheet name it writes in A2.
    #[test]
    fn a_formula_cells_share_is_counted_in_each_cell_once_a_reference_left_the_sheet_in_the_first()
    {
        let mut book = book(&[SHEET, LONG_SHEET]);
        let term = format!("'{LONG_SHEET}'!$A1");
        book.set_unchecked(0, 2, 1, &sum(&term, OFF_SHEET_TERMS))
            .unwrap();
        let cells = &mut book.model().workbook.worksheets[0].sheet_data;
        let shared = cells.cell(2, 1).unwrap().into_owned();
        cells.set_cell(1, 1, shared);
        assert_eq!(
            check(book.model()),
            Err(SheetError::FormulaWrittenTooLong {
                at: format!("{SHEET}!A2"),
                chars: OFF_SHEET_TERMS * (term.len() + 1) - 1,
            })
        );
    }

    /// Text that a save escapes, within the limit as typed, is refused where it is typed.
    #[test]
    fn a_formula_counts_the_escapes_a_save_writes() {
        let escapes = MAX_FORMULA_CHARS / ESCAPE_LOOKALIKE.len();
        let typed = format!("=\"{}\"", ESCAPE_LOOKALIKE.repeat(escapes));
        let chars = typed.len() - 1 + ESCAPE_GROWTH * escapes;
        let mut book = book(&[SHEET]);
        assert_eq!(
            book.set(0, 1, 1, &CellInput::Typed(typed)),
            Err(SheetError::FormulaWrittenTooLong {
                at: format!("{SHEET}!A1"),
                chars,
            })
        );
    }

    #[test_case("\"_x0041_\"", "\"_x005F_x0041_\"" ; "an_underscore_that_starts_an_escape")]
    #[test_case("\"\u{1}\u{1f}\"", "\"_x0001__x001F_\"" ; "characters_xml_forbids")]
    #[test_case("\"_x004G_\t\n\"", "\"_x004G_\t\n\"" ; "text_that_needs_no_escape")]
    fn a_saved_part_holds_escapes_for_what_xml_cannot(formula: &str, held: &str) {
        assert_eq!(saved(formula), held);
    }
}
