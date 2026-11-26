//! A `sheet` call's edits and reads: edits parsed into cells, applied to a workbook one cell at a
//! time while the cells the other side changed first are refused, and a range read back as
//! computed values.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::address::{Address, Rect, qualified, shown_sheet};
use super::book::{Book, CellInput, Format};
use super::diff::{BookDiff, Computed};
use super::{MAX_EDIT_CELLS, MAX_READ_BYTES, MAX_READ_CELLS, SheetError, formula, grid, named};

const FORMULA: char = '=';
const NOT_A_CELL: &str = "name one cell, such as Q1!C2; use sheet.write for a block";
const NO_RANGE: &str = "name the cells, such as Q1!B2:C9";

#[derive(Debug, Serialize, Deserialize)]
pub enum Edit {
    Input(CellInput),
    Format(Format),
}

/// One cell a call changes. `sheet` is the name the call gave, or `None` for the first sheet.
#[derive(Debug, Serialize, Deserialize)]
pub struct Planned {
    pub sheet: Option<String>,
    pub row: i32,
    pub column: i32,
    pub edit: Edit,
}

impl Planned {
    /// The cell as the call named it: `Q1!B3`, or `B3` on the first sheet.
    fn at(&self) -> String {
        let cell = Rect::cell(self.row, self.column);
        match &self.sheet {
            Some(sheet) => qualified(sheet, &cell),
            None => cell.a1(),
        }
    }
}

/// Refuses the first formula among `edits` past Excel's limits, naming its cell, before any
/// reaches the engine.
fn checked(edits: Vec<Planned>) -> Result<Vec<Planned>, SheetError> {
    for planned in &edits {
        if let Edit::Input(CellInput::Typed(text)) = &planned.edit {
            formula::check_typed(text, || planned.at())?;
        }
    }
    Ok(edits)
}

/// A cell left alone because the other side changed it since the version the call started from.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused {
    pub sheet: u32,
    pub row: i32,
    pub column: i32,
}

fn bounded(edits: Vec<Planned>) -> Result<Vec<Planned>, SheetError> {
    match edits.len() > MAX_EDIT_CELLS {
        true => Err(SheetError::TooManyEdits),
        false => Ok(edits),
    }
}

/// The cells of grid text written with its top-left cell at `at`. An empty cell clears it.
pub fn write(at: &str, text: &str) -> Result<Vec<Planned>, SheetError> {
    let address = Address::parse(at)?;
    let origin = address.rect.ok_or_else(|| SheetError::Address {
        text: at.to_owned(),
        reason: NOT_A_CELL.into(),
    })?;
    let rows = grid::parse(text)?;
    if rows.iter().map(Vec::len).sum::<usize>() > MAX_EDIT_CELLS {
        return Err(SheetError::TooManyEdits);
    }
    let mut edits = Vec::new();
    for (row_offset, row) in rows.into_iter().enumerate() {
        for (column_offset, cell) in row.into_iter().enumerate() {
            let input = match cell.is_empty() {
                true => CellInput::Clear,
                false => CellInput::Typed(cell),
            };
            edits.push(Planned {
                sheet: address.sheet.clone(),
                row: origin.top + offset(row_offset)?,
                column: origin.left + offset(column_offset)?,
                edit: Edit::Input(input),
            });
        }
    }
    checked(edits)
}

fn offset(index: usize) -> Result<i32, SheetError> {
    i32::try_from(index).map_err(|_| SheetError::TooManyEdits)
}

/// One cell for each address in `cells`: a string is typed as a user would type it, a number or
/// a boolean is stored as one, and `null` clears the cell.
pub fn set(cells: &Map<String, Value>) -> Result<Vec<Planned>, SheetError> {
    if cells.len() > MAX_EDIT_CELLS {
        return Err(SheetError::TooManyEdits);
    }
    let edits = cells
        .iter()
        .map(|(at, value)| {
            let address = Address::parse(at)?;
            let rect = address
                .rect
                .filter(|rect| rect.cells() == 1)
                .ok_or_else(|| SheetError::Address {
                    text: at.clone(),
                    reason: NOT_A_CELL.into(),
                })?;
            let input = match value {
                Value::String(text) => CellInput::Typed(text.clone()),
                Value::Number(number) => CellInput::Number(number.as_f64().unwrap_or_default()),
                Value::Bool(value) => CellInput::Bool(*value),
                Value::Null => CellInput::Clear,
                Value::Array(_) | Value::Object(_) => {
                    return Err(SheetError::Invalid(format!(
                        "{} takes a string, a number, a boolean or null",
                        named(at)
                    )));
                }
            };
            Ok(Planned {
                sheet: address.sheet,
                row: rect.top,
                column: rect.left,
                edit: Edit::Input(input),
            })
        })
        .collect::<Result<_, SheetError>>()?;
    checked(edits)
}

pub fn format(range: &str, format: &Format) -> Result<Vec<Planned>, SheetError> {
    if format.is_empty() {
        return Err(SheetError::Invalid(
            "name at least one of number, bold, italic, color, fill or align".to_owned(),
        ));
    }
    format.check()?;
    let address = Address::parse(range)?;
    let rect = address.rect.ok_or_else(|| SheetError::Address {
        text: range.to_owned(),
        reason: NO_RANGE.into(),
    })?;
    if rect.cells() > MAX_EDIT_CELLS as u64 {
        return Err(SheetError::TooManyEdits);
    }
    bounded(
        (rect.top..=rect.bottom)
            .flat_map(|row| (rect.left..=rect.right).map(move |column| (row, column)))
            .map(|(row, column)| Planned {
                sheet: address.sheet.clone(),
                row,
                column,
                edit: Edit::Format(format.clone()),
            })
            .collect(),
    )
}

/// The index of the sheet `name` names, else of the first sheet: with `theirs`, what the other
/// side changed since the version the call started from, the sheet that version's first sheet
/// is now, so an address without a sheet name keeps to the sheet the call's author saw first.
/// Refuses a sheet that cannot be followed from that version, since what changed in it is
/// unknown.
pub fn sheet_of(
    book: &Book,
    name: Option<&str>,
    theirs: Option<&BookDiff>,
) -> Result<u32, SheetError> {
    let Some(theirs) = theirs else {
        return book.sheet(name);
    };
    let Some(name) = name else {
        return theirs
            .first
            .and_then(|index| u32::try_from(index).ok())
            .ok_or(SheetError::FirstSheetLost);
    };
    let sheet = book.sheet(Some(name))?;
    match theirs
        .unfollowed_now
        .iter()
        .find(|(index, _)| *index == sheet as usize)
    {
        Some((_, unfollowed)) => Err(SheetError::Unfollowed(shown_sheet(unfollowed).into_owned())),
        None => Ok(sheet),
    }
}

/// Applies `edits` and recalculates. With `theirs`, what the other side changed since the
/// version the call started from, a cell they changed or filled in a sheet they added is left as
/// they left it and returned, and rows they inserted or deleted in a sheet the call edits refuse
/// the whole call.
pub fn apply(
    book: &mut Book,
    edits: &[Planned],
    theirs: Option<&BookDiff>,
) -> Result<Vec<Refused>, SheetError> {
    let mut refused = Vec::new();
    for planned in edits {
        let sheet = sheet_of(book, planned.sheet.as_deref(), theirs)?;
        if let Some(theirs) = theirs.and_then(|theirs| theirs.sheet(sheet as usize)) {
            if theirs.is_structural() {
                return Err(SheetError::Moved(shown_sheet(&theirs.name).into_owned()));
            }
            let conflict = theirs
                .changed(planned.row, planned.column)
                .is_some_and(|change| match &planned.edit {
                    Edit::Input(input) => {
                        change.retyped()
                            && change.after.as_ref().map_or("", |state| &state.input)
                                != input.typed()
                    }
                    Edit::Format(_) => change.restyled(),
                });
            if conflict {
                refused.push(Refused {
                    sheet,
                    row: planned.row,
                    column: planned.column,
                });
                continue;
            }
        }
        match &planned.edit {
            Edit::Input(input) => book.set(sheet, planned.row, planned.column, input)?,
            Edit::Format(format) => book.format(sheet, planned.row, planned.column, format)?,
        }
    }
    book.evaluate()?;
    Ok(refused)
}

/// The computed values of `range`, the used cells of the sheet it names when it names no cells,
/// or of the first sheet without a range: `{ range, values, formulas, errors }`, where `values`
/// holds one array per row and an error reads as its code.
pub fn read(book: &Book, range: Option<&str>) -> Result<Value, SheetError> {
    let address = range.map(Address::parse).transpose()?;
    let sheet = book.sheet(
        address
            .as_ref()
            .and_then(|address| address.sheet.as_deref()),
    )?;
    let name = book.sheet_name(sheet);
    let Some(rect) = address
        .and_then(|address| address.rect)
        .or_else(|| book.used(sheet))
    else {
        return Ok(
            json!({"range": shown_sheet(&name), "values": [], "formulas": {}, "errors": {}}),
        );
    };
    let range = qualified(&name, &rect);
    if rect.cells() > MAX_READ_CELLS as u64 {
        return Err(SheetError::TooManyReadCells {
            range,
            cells: rect.cells(),
        });
    }
    let mut formulas = Map::new();
    let mut errors = Map::new();
    let mut values = Vec::new();
    let mut text = 0;
    for row in rect.top..=rect.bottom {
        let mut cells = Vec::new();
        for column in rect.left..=rect.right {
            let Some(state) = book.state(sheet, row, column) else {
                cells.push(Value::Null);
                continue;
            };
            let at = Rect::cell(row, column).a1();
            text += state.value.text_len();
            if state.input.starts_with(FORMULA) {
                text += state.input.len();
                formulas.insert(at.clone(), Value::String(state.input.clone()));
            }
            if text > MAX_READ_BYTES {
                return Err(SheetError::TooMuchReadText(range));
            }
            if let Computed::Error(code) = &state.value {
                errors.insert(at, Value::String(code.clone()));
            }
            cells.push(state.value.json());
        }
        values.push(cells);
    }
    Ok(json!({"range": range, "values": values, "formulas": formulas, "errors": errors}))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::code::sheet::MAX_NUMBER_FORMAT_CHARS;
    use crate::code::sheet::book::tests::{LONG_TEXT_BYTES, book, repeating};
    use crate::code::sheet::diff::diff;

    /// A range of [`MAX_EDIT_CELLS`] cells.
    const EDIT_LIMIT_RANGE: &str = "A1:T1000";
    const LONG_COLOR: &str = "#FF0000FF0000";

    fn written(at: &str, text: &str) -> Book {
        let mut book = book(&[]);
        apply(&mut book, &write(at, text).unwrap(), None).unwrap();
        book
    }

    #[test]
    fn a_written_block_computes() {
        let book = written("Q1!A1", "Item,Cost\nRent,1200\nFood,300\nTotal,=SUM(B2:B3)");
        assert_eq!(
            read(&book, Some("Q1!A1:B4")).unwrap(),
            json!({
                "range": "Q1!A1:B4",
                "values": [["Item", "Cost"], ["Rent", 1200.0], ["Food", 300.0], ["Total", 1500.0]],
                "formulas": {"B4": "=SUM(B2:B3)"},
                "errors": {},
            })
        );
    }

    #[test_case(None ; "first_sheet")]
    #[test_case(Some("Q1!") ; "sheet_alone")]
    fn a_read_without_cells_reads_the_used_range(range: Option<&str>) {
        let book = written("B2", "1\t2\n=1/0\t");
        assert_eq!(
            read(&book, range).unwrap(),
            json!({
                "range": "Q1!B2:C3",
                "values": [[1.0, 2.0], ["#DIV/0!", null]],
                "formulas": {"B3": "=1/0"},
                "errors": {"B3": "#DIV/0!"},
            })
        );
    }

    #[test]
    fn a_set_types_strings_and_stores_numbers() {
        let mut book = written("A1", "2");
        let cells = json!({"B1": "=A1*3", "C1": 4.5, "D1": true, "A1": null});
        apply(&mut book, &set(cells.as_object().unwrap()).unwrap(), None).unwrap();
        assert_eq!(
            read(&book, Some("A1:D1")).unwrap()["values"],
            json!([[null, 0.0, 4.5, true]])
        );
    }

    #[test_case("Q1!A1:B2" ; "range")]
    #[test_case("Q1!" ; "sheet")]
    fn a_set_names_single_cells(at: &str) {
        let cells = json!({at: 1});
        let Err(SheetError::Address { reason, .. }) = set(cells.as_object().unwrap()) else {
            panic!("{at} was accepted");
        };
        assert_eq!(reason, NOT_A_CELL);
    }

    #[test]
    fn a_read_too_large_says_how_large() {
        let book = book(&[]);
        assert_eq!(
            read(&book, Some("A1:Z1000")),
            Err(SheetError::TooManyReadCells {
                range: "Q1!A1:Z1000".to_owned(),
                cells: 26_000,
            })
        );
    }

    #[test]
    fn a_read_refuses_cells_whose_text_passes_what_a_snippet_receives() {
        let copies = MAX_READ_BYTES / LONG_TEXT_BYTES;
        assert_eq!(
            read(&repeating(copies), None),
            Err(SheetError::TooMuchReadText(format!("Q1!A1:B{copies}")))
        );
    }

    #[test]
    fn an_empty_format_is_refused() {
        assert!(matches!(
            format("A1", &Format::default()),
            Err(SheetError::Invalid(_))
        ));
    }

    #[test]
    fn a_number_format_past_excels_length_is_refused_before_a_range_repeats_it() {
        let number = Format {
            number: Some("0".repeat(MAX_NUMBER_FORMAT_CHARS + 1)),
            ..Format::default()
        };
        assert_eq!(
            format(EDIT_LIMIT_RANGE, &number).unwrap_err(),
            SheetError::NumberFormatTooLong
        );
    }

    #[test_case(Format { color: Some(LONG_COLOR.to_owned()), ..Format::default() } ; "color")]
    #[test_case(Format { fill: Some(LONG_COLOR.to_owned()), ..Format::default() } ; "fill")]
    fn a_color_apply_refuses_is_refused_before_a_range_repeats_it(colored: Format) {
        assert!(matches!(
            format(EDIT_LIMIT_RANGE, &colored),
            Err(SheetError::Invalid(_))
        ));
    }

    /// The other side changed B2 and C3 since the version a call started from: its edit of A1
    /// lands, its edit of B2 is refused, and its edit of C3 to what C3 already holds is no clash.
    #[test]
    fn only_cells_both_sides_changed_are_refused() {
        let base = book(&[(1, 1, "a"), (2, 2, "b"), (3, 3, "c")]);
        let mut current = book(&[(1, 1, "a"), (2, 2, "theirs"), (3, 3, "same")]);
        let theirs = diff(&base.snapshot().unwrap(), &current.snapshot().unwrap());
        let cells = json!({"A1": "mine", "B2": "mine", "C3": "same"});
        let refused = apply(
            &mut current,
            &set(cells.as_object().unwrap()).unwrap(),
            Some(&theirs),
        )
        .unwrap();
        assert_eq!(
            refused,
            [Refused {
                sheet: 0,
                row: 2,
                column: 2
            }]
        );
        assert_eq!(
            read(&current, Some("A1:C3")).unwrap()["values"],
            json!([
                ["mine", null, null],
                [null, "theirs", null],
                [null, null, "same"]
            ])
        );
    }

    #[test]
    fn rows_the_other_side_moved_refuse_the_call() {
        let base = book(&[(1, 1, "a"), (2, 1, "b")]);
        let mut current = book(&[(1, 1, "a"), (2, 1, "new"), (3, 1, "b")]);
        let theirs = diff(&base.snapshot().unwrap(), &current.snapshot().unwrap());
        let edits = write("A4", "mine").unwrap();
        assert_eq!(
            apply(&mut current, &edits, Some(&theirs)),
            Err(SheetError::Moved("Q1".to_owned()))
        );
    }
}
