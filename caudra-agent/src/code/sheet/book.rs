//! One workbook in IronCalc: loaded under the bounds, edited a cell at a time, recalculated, and
//! saved back to `.xlsx` bytes.

use std::collections::{BTreeMap, HashSet};
use std::fmt::{self, Display, Formatter};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;

use ironcalc::base::Model;
use ironcalc::base::cell::CellValue;
use ironcalc::base::cf_types::{CfRule, Cfvo, ConditionalFormatting};
use ironcalc::base::locale::get_locale;
use ironcalc::base::types::{
    Cell, CellType, Color, FormulaValue, HorizontalAlignment, SpillValue, Style, Workbook,
    Worksheet,
};
use ironcalc::export::save_xlsx_to_writer;
use ironcalc::import::load_from_xlsx_bytes;
use serde::{Deserialize, Serialize};

use super::address::{Rect, qualified, same_sheet, shown_sheet};
use super::depth::{self, Refused};
use super::diff::{CellState, Computed, SheetSnapshot, Snapshot};
use super::formula::{self, Excess, FORMULA_START, Form, in_conditional_format, in_defined_name};
use super::{
    MAX_CELL_TEXT_BYTES, MAX_CELLS, MAX_ENGINE_BYTES, MAX_NEW_SHEET_NAME_CHARS, MAX_NEW_SHEETS,
    MAX_NUMBER_FORMAT_CHARS, SheetError, archive, named, quoted, written,
};
use crate::media_diff::js_number;
use crate::media_diff::sheet::{BookCell, BookSheet, ValueType};

const BOOK_NAME: &str = "workbook";
/// The characters Excel refuses anywhere in a sheet name.
const FORBIDDEN_IN_SHEET_NAMES: [char; 7] = ['\\', '/', '*', '?', ':', '[', ']'];
/// The character Excel refuses at either end of a sheet name.
const SHEET_NAME_QUOTE: char = '\'';
const ENGINE_BYTES: &str = "the workbook's engine encoding";
const UNDECODABLE: &str = "not a workbook in the engine's encoding";
const LOCALE: &str = "en";
const TIMEZONE: &str = "UTC";
const LANGUAGE: &str = "en";
const HEX_DIGITS: usize = 6;
const COLOR_PREFIX: char = '#';
/// What a sheet's shared formula that no cell names becomes. IronCalc keeps one once its cell
/// changes or a merge covers it, and parses and saves every one, so a long one would refuse a
/// save no cell asks for. Replacing it keeps the indices cells name.
const UNNAMED_FORMULA: &str = "0";
/// The most formulas a notice of what the web viewer's copy left out names, before it counts the
/// rest.
const MAX_NOTED_REFUSED: usize = 5;
const NOTED_SEPARATOR: &str = ", ";
const NOTED_NAME: &str = "the defined name";
const NOTED_FORMAT: &str = "the conditional format on";
const NOTED_MORE: &str = "and";
const NOTED_MORE_END: &str = "more";
const COPY_NOTICE: &str =
    "These formulas nest or recurse too deeply for the browser's spreadsheet engine:";
const COPY_KEPT: &str = "Their cells show the values Caudra computed, and this copy leaves out the defined names and conditional formats among them. The file on disk is unchanged.";
const COPY_VALUES: &str = "Leaving them out changes how other formulas read, so every cell of this copy shows the value Caudra computed, and the copy has no formulas, defined names or conditional formats. The file on disk is unchanged.";
/// How many times the web viewer's copy is measured again, after it left out what the last
/// measure refused, before every cell of it holds its value instead.
const MAX_COPY_PASSES: usize = 4;
/// The decimal separator of the locales whose typed formulas the web viewer checks as IronCalc
/// reads them, with `,` between arguments: a locale changes how IronCalc reads a formula by its
/// decimal separator alone (ironcalc_base 0.9.1 `expressions/lexer/mod.rs:230-250`,
/// `expressions/parser/mod.rs:394-403`).
const VIEWER_DECIMAL: &str = ".";
const LOCALE_NOTICE: &str = "This workbook uses the locale";
const LOCALE_READ_ONLY: &str = "The browser checks typed formulas only under a locale with a decimal point, so this copy is read-only.";
const DISK_UNCHANGED: &str = "The file on disk is unchanged.";

/// A cell that holds a number, and the number exactly as the engine computed it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellNumber {
    pub sheet: u32,
    pub row: i32,
    pub column: i32,
    pub value: f64,
}

/// What a call writes into one cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CellInput {
    /// Text as a user types it: `=` starts a formula, numbers and `TRUE` read as such, and a
    /// leading `'` keeps the rest as text.
    Typed(String),
    Number(f64),
    Bool(bool),
    Clear,
}

impl CellInput {
    /// The input as [`CellState::input`] would read it back, for comparing a planned edit with a
    /// cell's current content.
    pub fn typed(&self) -> String {
        match self {
            Self::Typed(text) => text.clone(),
            Self::Number(number) => number.to_string(),
            Self::Bool(value) => value.to_string().to_uppercase(),
            Self::Clear => String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    Left,
    Center,
    Right,
}

/// The formatting a call applies to a range; only what it sets changes.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Format {
    pub number: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub color: Option<String>,
    pub fill: Option<String>,
    pub align: Option<Align>,
}

impl Format {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Refuses a number format past Excel's length and a color [`Format::apply`] refuses, before
    /// a range repeats them.
    pub fn check(&self) -> Result<(), SheetError> {
        if self
            .number
            .as_ref()
            .is_some_and(|number| number.chars().count() > MAX_NUMBER_FORMAT_CHARS)
        {
            return Err(SheetError::NumberFormatTooLong);
        }
        for color in [&self.color, &self.fill].into_iter().flatten() {
            rgb(color)?;
        }
        Ok(())
    }

    fn apply(&self, style: &mut Style) -> Result<(), SheetError> {
        if let Some(number) = &self.number {
            style.num_fmt.clone_from(number);
        }
        if let Some(bold) = self.bold {
            style.font.b = bold;
        }
        if let Some(italic) = self.italic {
            style.font.i = italic;
        }
        if let Some(color) = &self.color {
            style.font.color = rgb(color)?;
        }
        if let Some(fill) = &self.fill {
            style.fill.color = rgb(fill)?;
        }
        if let Some(align) = self.align {
            style.alignment.get_or_insert_default().horizontal = match align {
                Align::Left => HorizontalAlignment::Left,
                Align::Center => HorizontalAlignment::Center,
                Align::Right => HorizontalAlignment::Right,
            };
        }
        Ok(())
    }
}

fn rgb(color: &str) -> Result<Color, SheetError> {
    color
        .strip_prefix(COLOR_PREFIX)
        .filter(|hex| hex.len() == HEX_DIGITS && hex.chars().all(|char| char.is_ascii_hexdigit()))
        .map(|hex| Color::Rgb(format!("{COLOR_PREFIX}{}", hex.to_ascii_uppercase())))
        .ok_or_else(|| SheetError::Invalid(format!("{} is not a #RRGGBB color", quoted(color))))
}

pub struct Book {
    model: Model<'static>,
    /// Features the file had that a save would drop.
    dropped: Vec<&'static str>,
    default_style: String,
}

/// A workbook as the web viewer's engine can load it, and why the viewer shows it read-only.
pub struct BrowserCopy {
    /// The copy in the engine's encoding.
    pub encoded: Vec<u8>,
    /// What the copy leaves out, as the viewer shows it.
    pub notice: String,
}

fn engine(error: impl ToString) -> SheetError {
    SheetError::Engine(error.to_string())
}

/// The `.xlsx` workbook in `bytes` in IronCalc, parsed but not computed, once its formulas passed
/// Excel's nesting limit, each shared formula no cell names replaced first.
fn parsed(bytes: &[u8]) -> Result<Model<'static>, SheetError> {
    Model::from_workbook(checked(bytes)?, LANGUAGE).map_err(engine)
}

/// The `.xlsx` workbook in `bytes`, unparsed, once its formulas passed Excel's nesting limit, each
/// shared formula no cell names replaced first.
fn checked(bytes: &[u8]) -> Result<Workbook, SheetError> {
    let mut workbook = load_from_xlsx_bytes(bytes, BOOK_NAME, LOCALE, TIMEZONE)
        .map_err(|error| SheetError::Archive(error.to_string()))?;
    replace_unnamed_formulas(&mut workbook);
    check_formulas(&workbook, |formula, _| formula::check_nesting(formula))?;
    Ok(workbook)
}

/// Whether the web viewer checks formulas typed under `locale` as IronCalc reads them.
fn viewer_reads(locale: &str) -> bool {
    get_locale(locale).is_ok_and(|locale| locale.numbers.symbols.decimal == VIEWER_DECIMAL)
}

/// The formula of `refusal`, in `workbook`, as prose names it.
fn noted(refusal: &Refused, workbook: &Workbook) -> String {
    let sheet_name = |sheet: u32| {
        workbook
            .worksheets
            .get(sheet as usize)
            .map(|sheet| sheet.name.as_str())
            .unwrap_or_default()
    };
    match refusal {
        Refused::Cell { sheet, row, column } => {
            super::named(&qualified(sheet_name(*sheet), &Rect::cell(*row, *column)))
        }
        Refused::Name { name, .. } => format!("{NOTED_NAME} {}", super::named(name)),
        Refused::Format { sheet, index } => {
            let range = workbook.worksheets[*sheet as usize].conditional_formatting[*index]
                .range
                .as_str();
            format!(
                "{NOTED_FORMAT} {}",
                super::named(&format!("{}!{range}", shown_sheet(sheet_name(*sheet))))
            )
        }
    }
}

/// The formulas a notice names: the first [`MAX_NOTED_REFUSED`] as prose, and how many more,
/// none of those put into words.
#[derive(Default)]
struct Noted {
    named: Vec<String>,
    more: usize,
}

impl Noted {
    /// `refused`, in `workbook`, noted after what is noted already.
    fn add(&mut self, refused: &[Refused], workbook: &Workbook) {
        for refusal in refused {
            match self.named.len() < MAX_NOTED_REFUSED {
                true => self.named.push(noted(refusal, workbook)),
                false => self.more += 1,
            }
        }
    }

    fn of(refused: &[Refused], workbook: &Workbook) -> Self {
        let mut noted = Self::default();
        noted.add(refused, workbook);
        noted
    }
}

impl Display for Noted {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.write_str(&self.named.join(NOTED_SEPARATOR))?;
        if self.more > 0 {
            write!(
                formatter,
                "{NOTED_SEPARATOR}{NOTED_MORE} {} {NOTED_MORE_END}",
                self.more
            )?;
        }
        Ok(())
    }
}

/// What the web viewer's engine refuses in `workbook`, measured on a model IronCalc builds without
/// its conditional formats, so that it evaluates none of them, nor any cell they read, before
/// they are measured (ironcalc_base 0.9.1 `model.rs` `from_workbook`).
fn refused_unevaluated(workbook: &Workbook) -> Result<Vec<Refused>, SheetError> {
    let mut detached = workbook.clone();
    for sheet in &mut detached.worksheets {
        sheet.conditional_formatting.clear();
    }
    let model = Model::from_workbook(detached, LANGUAGE).map_err(engine)?;
    let formats: Vec<&[ConditionalFormatting]> = workbook
        .worksheets
        .iter()
        .map(|sheet| sheet.conditional_formatting.as_slice())
        .collect();
    Ok(depth::refused_with_formats(&model, &formats))
}

/// Has each cell of the sheet `sheet` of `workbook` whose formula `kept` picks by its row and
/// column, and the cells its array formula fills, hold the values they computed, in place of the
/// formula.
fn keep_values(
    workbook: &mut Workbook,
    sheet: usize,
    kept: impl Fn(i32, i32) -> bool,
) -> Result<(), SheetError> {
    let Workbook {
        worksheets,
        shared_strings,
        ..
    } = workbook;
    let Some(worksheet) = worksheets.get_mut(sheet) else {
        return Ok(());
    };
    let mut values: Vec<(i32, i32, Kept, i32)> = Vec::new();
    for (row, column, cell) in worksheet.sheet_data.cells() {
        match &*cell {
            Cell::CellFormula { v, s, .. } | Cell::ArrayFormula { v, s, .. }
                if kept(row, column) =>
            {
                values.push((row, column, Kept::of_formula(v), *s));
            }
            Cell::SpillCell { a, v, s } if kept(a.0, a.1) => {
                values.push((row, column, Kept::of_spill(v), *s));
            }
            _ => {}
        }
    }
    for (row, column, value, style) in values {
        match value {
            Kept::Number(number) => worksheet.set_cell_with_number(row, column, number, style),
            Kept::Bool(value) => worksheet.set_cell_with_boolean(row, column, value, style),
            Kept::Text(text) => {
                let index = match shared_strings.iter().position(|shared| *shared == text) {
                    Some(index) => index,
                    None => {
                        shared_strings.push(text);
                        shared_strings.len() - 1
                    }
                };
                let index = i32::try_from(index).map_err(engine)?;
                worksheet.set_cell_with_string(row, column, index, style)
            }
            Kept::Error(error) => worksheet.set_cell_with_error(row, column, error, style),
            Kept::Empty => worksheet.cell_clear_contents_with_style(row, column, style),
        }
        .map_err(engine)?;
    }
    Ok(())
}

/// Takes the formulas of `refused` out of `workbook`: each such cell holds the value it computed,
/// and such defined names and conditional formats are gone.
fn leave_out(refused: &[Refused], workbook: &mut Workbook) -> Result<(), SheetError> {
    let mut cells: BTreeMap<usize, HashSet<(i32, i32)>> = BTreeMap::new();
    let mut names = HashSet::new();
    for refusal in refused {
        match refusal {
            Refused::Cell { sheet, row, column } => {
                cells
                    .entry(*sheet as usize)
                    .or_default()
                    .insert((*row, *column));
            }
            Refused::Name { name, sheet_id } => {
                names.insert((name.clone(), *sheet_id));
            }
            Refused::Format { .. } => {}
        }
    }
    for (sheet, cells) in cells {
        keep_values(workbook, sheet, |row, column| {
            cells.contains(&(row, column))
        })?;
    }
    workbook
        .defined_names
        .retain(|defined| !names.contains(&(defined.name.clone(), defined.sheet_id)));
    for refusal in refused.iter().rev() {
        if let Refused::Format { sheet, index } = refusal {
            workbook.worksheets[*sheet as usize]
                .conditional_formatting
                .remove(*index);
        }
    }
    Ok(())
}

/// Has every cell of `workbook` hold the value it computed, without its formula, and takes out
/// every defined name and conditional format.
fn keep_every_value(workbook: &mut Workbook) -> Result<(), SheetError> {
    for sheet in 0..workbook.worksheets.len() {
        keep_values(workbook, sheet, |_, _| true)?;
        workbook.worksheets[sheet].conditional_formatting.clear();
    }
    workbook.defined_names.clear();
    Ok(())
}

/// The value a formula computed, as a cell holds one without a formula.
enum Kept {
    Number(f64),
    Bool(bool),
    Text(String),
    Error(ironcalc::base::expressions::token::Error),
    Empty,
}

impl Kept {
    fn of_formula(value: &FormulaValue) -> Self {
        match value {
            FormulaValue::Number(number) => Self::Number(*number),
            FormulaValue::Boolean(value) => Self::Bool(*value),
            FormulaValue::Text(text) => Self::Text(text.clone()),
            FormulaValue::Error { ei, .. } => Self::Error(ei.clone()),
            FormulaValue::Unevaluated => Self::Empty,
        }
    }

    fn of_spill(value: &SpillValue) -> Self {
        match value {
            SpillValue::Number(number) => Self::Number(*number),
            SpillValue::Boolean(value) => Self::Bool(*value),
            SpillValue::Text(text) => Self::Text(text.clone()),
            SpillValue::Error(error) => Self::Error(error.clone()),
        }
    }
}

impl Book {
    /// A new workbook with `sheets`, or IronCalc's one default sheet when empty.
    pub fn create(sheets: &[String]) -> Result<Self, SheetError> {
        let mut model = Model::new_empty(BOOK_NAME, LOCALE, TIMEZONE, LANGUAGE).map_err(engine)?;
        for (index, name) in sheets.iter().enumerate() {
            match index {
                0 => model.rename_sheet_by_index(0, name),
                _ => model.add_sheet(name),
            }
            .map_err(engine)?;
        }
        Ok(Self::of(model, Vec::new()))
    }

    /// Refuses `sheets` for a new workbook when they are more than [`MAX_NEW_SHEETS`], one is a
    /// name Excel refuses, or two differ only in case, which [`Book::create`] would find only
    /// after adding each sheet before it.
    pub fn check_new_sheets(sheets: &[String]) -> Result<(), SheetError> {
        if sheets.len() > MAX_NEW_SHEETS {
            return Err(SheetError::TooManySheets);
        }
        for (index, name) in sheets.iter().enumerate() {
            if name.is_empty()
                || name.chars().nth(MAX_NEW_SHEET_NAME_CHARS).is_some()
                || name.contains(FORBIDDEN_IN_SHEET_NAMES)
                || name.starts_with(SHEET_NAME_QUOTE)
                || name.ends_with(SHEET_NAME_QUOTE)
            {
                return Err(SheetError::SheetName(shown_sheet(name).into_owned()));
            }
            if sheets[..index]
                .iter()
                .any(|earlier| same_sheet(earlier, name))
            {
                return Err(SheetError::SameSheetName(name.clone()));
            }
        }
        Ok(())
    }

    /// The workbook in `bytes`, recalculated, once its archive passed the bounds and its formulas
    /// Excel's limits as the file holds them, and Excel's nesting limit as IronCalc keeps them,
    /// which can run longer and nest deeper, each shared formula no cell names replaced first.
    pub fn load(bytes: &[u8]) -> Result<Self, SheetError> {
        let dropped = archive::inspect(bytes)?;
        let mut book = Self::of(parsed(bytes)?, dropped);
        book.evaluate()?;
        Ok(book)
    }

    /// Refuses a save from the web viewer over the `.xlsx` workbook in `bytes`, whose archive
    /// passed the bounds, while it holds a formula past what the viewer's engine takes, as the
    /// viewer showed it a read-only copy. Its formulas are parsed but not computed.
    pub fn check_replaceable_by_viewer(bytes: &[u8]) -> Result<(), SheetError> {
        let workbook = checked(bytes)?;
        let refused = refused_unevaluated(&workbook)?;
        match refused.is_empty() {
            true => Ok(()),
            false => Err(SheetError::ViewerReadOnly(
                Noted::of(&refused, &workbook).to_string(),
            )),
        }
    }

    /// The workbook in IronCalc's own encoding, as the web viewer's engine sends it back,
    /// recalculated once it passed the bounds, the cell bound before IronCalc models it, and its
    /// formulas Excel's limits as IronCalc keeps them, since no file bounds how long they run,
    /// each shared formula no cell names replaced first. Pairs with [`Book::to_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SheetError> {
        within_engine_bytes(bytes.len())?;
        let mut workbook: Workbook =
            bitcode::decode(bytes).map_err(|error| engine(format!("{UNDECODABLE}: {error}")))?;
        within_cell_bound(&workbook)?;
        replace_unnamed_formulas(&mut workbook);
        check_formulas(&workbook, formula::check)?;
        let model = Model::from_workbook(workbook, LANGUAGE).map_err(engine)?;
        let mut book = Self::of(model, Vec::new());
        book.evaluate()?;
        Ok(book)
    }

    /// The workbook in IronCalc's own encoding, which the web viewer's engine of the same
    /// version loads, holding no shared formula that no cell names. The model keeps those, as
    /// IronCalc's lookup of its shared formulas follows their list.
    pub fn to_bytes(&self) -> Vec<u8> {
        let workbook = &self.model.workbook;
        if unnamed_formulas(workbook).next().is_none() {
            return bitcode::encode(workbook);
        }
        let mut replaced = workbook.clone();
        replace_unnamed_formulas(&mut replaced);
        bitcode::encode(&replaced)
    }

    fn of(model: Model<'static>, dropped: Vec<&'static str>) -> Self {
        Self {
            model,
            dropped,
            default_style: style_key(&Style::default()),
        }
    }

    pub fn dropped(&self) -> &[&'static str] {
        &self.dropped
    }

    pub fn save(&self) -> Result<Vec<u8>, SheetError> {
        save_xlsx_to_writer(&self.model, Cursor::new(Vec::new()))
            .map(Cursor::into_inner)
            .map_err(engine)
    }

    /// Refuses the workbook while a save would write one of its formulas past Excel's limits,
    /// naming where that formula is. A workbook that holds one still opens, reads and edits.
    pub fn savable(&self) -> Result<(), SheetError> {
        written::check(&self.model)
    }

    /// Refuses the workbook while [`Book::from_bytes`] would refuse what [`Book::to_bytes`]
    /// gives, so the web viewer could not save it, naming where the formula it refuses is. Checks
    /// the workbook as it is, which a load left without a shared formula no cell names, so
    /// nothing decodes or evaluates it again. The caller bounds the bytes' size.
    pub fn savable_by_viewer(&self) -> Result<(), SheetError> {
        within_cell_bound(&self.model.workbook)?;
        check_formulas(&self.model.workbook, formula::check)
    }

    /// The workbook as the web viewer's engine can load it, once computed, when it holds formulas
    /// past what that engine takes: a copy in the engine's encoding where each such cell holds the
    /// value it computed, without such defined names and conditional formats, and a notice that
    /// names them. None when it holds none. Leaving out a defined name changes how IronCalc reads
    /// each formula that spells it (ironcalc_base 0.9.1 `expressions/parser/mod.rs:1005-1017`,
    /// `parser/lambda.rs:60-80`), so the copy is measured again until it holds none; past
    /// [`MAX_COPY_PASSES`] every cell holds its value, and the copy holds no formula. A workbook
    /// whose locale reads typed formulas otherwise than the viewer checks them is always a
    /// read-only copy, with the formulas the engine refuses left out all the same, as the engine
    /// evaluates the copy when it opens it. The viewer opens every workbook in the language `en`.
    pub fn browser_copy(&self) -> Result<Option<BrowserCopy>, SheetError> {
        let locale = &self.model.workbook.settings.locale;
        let unread = (!viewer_reads(locale)).then(|| {
            format!(
                "{LOCALE_NOTICE} {}. {LOCALE_READ_ONLY}",
                super::named(locale)
            )
        });
        let copy = self.depth_copy()?;
        Ok(match (unread, copy) {
            (Some(unread), Some(copy)) => Some(BrowserCopy {
                notice: format!("{unread} {}", copy.notice),
                ..copy
            }),
            (Some(unread), None) => Some(BrowserCopy {
                encoded: self.to_bytes(),
                notice: format!("{unread} {DISK_UNCHANGED}"),
            }),
            (None, copy) => copy,
        })
    }

    /// The copy of [`Self::browser_copy`] without the formulas past what the web viewer's engine
    /// takes, None when it holds none.
    fn depth_copy(&self) -> Result<Option<BrowserCopy>, SheetError> {
        let mut refused = depth::refused(&self.model);
        if refused.is_empty() {
            return Ok(None);
        }
        let mut workbook = self.model.workbook.clone();
        let mut left_out = Noted::default();
        for _ in 0..MAX_COPY_PASSES {
            left_out.add(&refused, &workbook);
            leave_out(&refused, &mut workbook)?;
            replace_unnamed_formulas(&mut workbook);
            refused = refused_unevaluated(&workbook)?;
            if refused.is_empty() {
                return Ok(Some(BrowserCopy {
                    encoded: bitcode::encode(&workbook),
                    notice: format!("{COPY_NOTICE} {left_out}. {COPY_KEPT}"),
                }));
            }
        }
        keep_every_value(&mut workbook)?;
        replace_unnamed_formulas(&mut workbook);
        Ok(Some(BrowserCopy {
            encoded: bitcode::encode(&workbook),
            notice: format!("{COPY_NOTICE} {left_out}. {COPY_VALUES}"),
        }))
    }

    /// Recalculates every formula, once the workbook is within the cell bound, and refuses it
    /// when the cells its array formulas fill as they compute take it past the bound, as the next
    /// evaluation, an edit's or a save's, would.
    pub fn evaluate(&mut self) -> Result<(), SheetError> {
        within_cell_bound(&self.model.workbook)?;
        self.model.evaluate();
        within_cell_bound(&self.model.workbook)
    }

    pub fn sheet_names(&self) -> Vec<String> {
        self.model
            .get_worksheets_properties()
            .into_iter()
            .map(|sheet| sheet.name)
            .collect()
    }

    /// The index of the sheet `name` names, or of the first sheet.
    pub fn sheet(&self, name: Option<&str>) -> Result<u32, SheetError> {
        let names = self.sheet_names();
        let Some(name) = name else {
            return Ok(0);
        };
        names
            .iter()
            .position(|sheet| same_sheet(sheet, name))
            .and_then(|index| u32::try_from(index).ok())
            .ok_or_else(|| {
                let names: Vec<String> =
                    names.iter().map(|name| named(&shown_sheet(name))).collect();
                SheetError::NoSheet(name.to_owned(), names.join(", "))
            })
    }

    pub fn sheet_name(&self, sheet: u32) -> String {
        self.sheet_names()
            .into_iter()
            .nth(sheet as usize)
            .unwrap_or_default()
    }

    /// Writes `input` into a cell, refusing a formula past Excel's limits as typed, as IronCalc
    /// keeps it, or as a save writes it.
    pub fn set(
        &mut self,
        sheet: u32,
        row: i32,
        column: i32,
        input: &CellInput,
    ) -> Result<(), SheetError> {
        let at = |book: &Self| qualified(&book.sheet_name(sheet), &Rect::cell(row, column));
        if let CellInput::Typed(text) = input {
            formula::check_typed(text, || at(self))?;
        }
        match input {
            CellInput::Typed(text) => self.model.set_user_input(sheet, row, column, text.clone()),
            CellInput::Number(number) => self
                .model
                .update_cell_with_number(sheet, row, column, *number),
            CellInput::Bool(value) => self.model.update_cell_with_bool(sheet, row, column, *value),
            CellInput::Clear => self.model.set_user_input(sheet, row, column, String::new()),
        }
        .map_err(engine)?;
        if let Some(kept) = self.kept_formula(sheet, row, column) {
            formula::check(kept, Form::Engine).map_err(|excess| excess.at(named(&at(self))))?;
        }
        written::check_cell(&self.model, sheet, row, column)
    }

    /// Writes typed `text` into a cell unchecked, as the web viewer's engine does, so tests can
    /// make a save that holds what [`Book::set`] refuses.
    #[cfg(debug_assertions)]
    pub fn set_unchecked(
        &mut self,
        sheet: u32,
        row: i32,
        column: i32,
        text: &str,
    ) -> Result<(), SheetError> {
        self.model
            .set_user_input(sheet, row, column, text.to_owned())
            .map_err(engine)
    }

    /// IronCalc's model, so tests can change a workbook as another program would.
    #[cfg(test)]
    pub fn model(&mut self) -> &mut Model<'static> {
        &mut self.model
    }

    /// The formula of a cell as IronCalc keeps it.
    fn kept_formula(&self, sheet: u32, row: i32, column: i32) -> Option<&str> {
        let worksheet = self
            .model
            .workbook
            .worksheets
            .get(usize::try_from(sheet).ok()?)?;
        let index = worksheet.cell(row, column)?.get_formula()?;
        worksheet
            .shared_formulas
            .get(usize::try_from(index).ok()?)
            .map(String::as_str)
    }

    pub fn format(
        &mut self,
        sheet: u32,
        row: i32,
        column: i32,
        format: &Format,
    ) -> Result<(), SheetError> {
        let mut style = self
            .model
            .get_style_for_cell(sheet, row, column)
            .map_err(engine)?;
        format.apply(&mut style)?;
        self.model
            .set_cell_style(sheet, row, column, &style)
            .map_err(engine)
    }

    /// The rectangle holding every cell of `sheet` that has content or formatting.
    pub fn used(&self, sheet: u32) -> Option<Rect> {
        self.model
            .get_all_cells()
            .into_iter()
            .filter(|cell| cell.index == sheet)
            .map(|cell| Rect::cell(cell.row, cell.column))
            .reduce(Rect::union)
    }

    /// The cell as the sheet shows it: its value under its number format, empty for an empty
    /// cell.
    pub fn shown(&self, sheet: u32, row: i32, column: i32) -> String {
        self.model
            .get_formatted_cell_value(sheet, row, column)
            .unwrap_or_default()
    }

    /// What `sheet` holds at `row`, `column`; `None` for a cell with neither content nor
    /// formatting.
    pub fn state(&self, sheet: u32, row: i32, column: i32) -> Option<CellState> {
        let input = self
            .model
            .get_localized_cell_content(sheet, row, column)
            .ok()?;
        let style = self
            .model
            .get_cell_style_or_none(sheet, row, column)
            .ok()
            .flatten()
            .map(|style| style_key(&style))
            .filter(|style| *style != self.default_style)
            .unwrap_or_default();
        if input.is_empty() && style.is_empty() {
            return None;
        }
        let value = match self
            .model
            .get_cell_value_by_index(sheet, row, column)
            .ok()?
        {
            CellValue::None => Computed::Empty,
            CellValue::String(text)
                if self.model.get_cell_type(sheet, row, column).ok()? == CellType::ErrorValue =>
            {
                Computed::Error(text)
            }
            CellValue::String(text) if text.is_empty() => Computed::Empty,
            CellValue::String(text) => Computed::Text(text),
            CellValue::Number(number) => Computed::Number(number),
            CellValue::Boolean(value) => Computed::Bool(value),
        };
        let shown = self.shown(sheet, row, column);
        Some(CellState {
            input,
            value,
            shown,
            style,
        })
    }

    /// The state of every cell, refused once their text passes [`MAX_CELL_TEXT_BYTES`] together,
    /// so cells that each repeat one long text cannot multiply it without bound.
    pub fn snapshot(&self) -> Result<Snapshot, SheetError> {
        let mut sheets: Vec<SheetSnapshot> = self
            .model
            .get_worksheets_properties()
            .into_iter()
            .map(|sheet| SheetSnapshot {
                name: sheet.name,
                id: sheet.sheet_id,
                rows: BTreeMap::new(),
            })
            .collect();
        let mut text = 0;
        for cell in self.model.get_all_cells() {
            let Some(state) = self.state(cell.index, cell.row, cell.column) else {
                continue;
            };
            text += state.text_len();
            if text > MAX_CELL_TEXT_BYTES {
                return Err(SheetError::TooMuchCellText);
            }
            if let Some(sheet) = sheets.get_mut(cell.index as usize) {
                sheet
                    .rows
                    .entry(cell.row)
                    .or_default()
                    .insert(cell.column, state);
            }
        }
        Ok(Snapshot { sheets })
    }

    /// Every sheet's cells that hold content, as the web's visual diff reads them to compare:
    /// what was typed, what it shows, the type of what it holds and its value apart from its
    /// format, a number's with every bit of it as JavaScript writes it, and its formatting.
    /// Refused once their text passes [`MAX_CELL_TEXT_BYTES`] together.
    pub fn book_sheets(&self) -> Result<Vec<BookSheet>, SheetError> {
        let mut sheets: Vec<BookSheet> = self
            .model
            .get_worksheets_properties()
            .into_iter()
            .map(|sheet| BookSheet {
                name: sheet.name,
                rows: BTreeMap::new(),
            })
            .collect();
        let mut text = 0;
        for (index, worksheet) in self.model.workbook.worksheets.iter().enumerate() {
            let sheet = index as u32;
            for (row, column, cell) in worksheet.sheet_data.cells() {
                if matches!(*cell, Cell::EmptyCell { .. }) {
                    continue;
                }
                let input = self
                    .model
                    .get_localized_cell_content(sheet, row, column)
                    .map_err(engine)?;
                let shown = self.shown(sheet, row, column);
                let value_type = match self
                    .model
                    .get_cell_type(sheet, row, column)
                    .map_err(engine)?
                {
                    CellType::Number => ValueType::Number,
                    CellType::LogicalValue => ValueType::Boolean,
                    CellType::ErrorValue => ValueType::Error,
                    _ => ValueType::Text,
                };
                let value = match (
                    value_type,
                    self.model.get_cell_value_by_index(sheet, row, column),
                ) {
                    (ValueType::Number, Ok(CellValue::Number(number))) => js_number(number),
                    _ => shown.clone(),
                };
                let style = self
                    .model
                    .get_cell_style_or_none(sheet, row, column)
                    .ok()
                    .flatten()
                    .map(|style| style_key(&style))
                    .unwrap_or_default();
                text += input.len() + shown.len() + value.len();
                if text > MAX_CELL_TEXT_BYTES {
                    return Err(SheetError::TooMuchCellText);
                }
                if let Some(book_sheet) = sheets.get_mut(index) {
                    book_sheet.rows.entry(row).or_default().insert(
                        column,
                        BookCell {
                            input,
                            shown,
                            value_type,
                            value,
                            style,
                        },
                    );
                }
            }
        }
        Ok(sheets)
    }

    /// Every cell that holds a number, typed or computed, with every bit of it, which the cell's
    /// shown text and IronCalc's typed content round to 15 digits.
    pub fn numbers(&self) -> Vec<CellNumber> {
        self.model
            .get_all_cells()
            .into_iter()
            .filter_map(|cell| {
                match self
                    .model
                    .get_cell_value_by_index(cell.index, cell.row, cell.column)
                {
                    Ok(CellValue::Number(value)) => Some(CellNumber {
                        sheet: cell.index,
                        row: cell.row,
                        column: cell.column,
                        value,
                    }),
                    _ => None,
                }
            })
            .collect()
    }
}

/// A key that tells `style` apart from other styles in a few bytes, however long its number
/// format or font name, so many cells sharing one style keep the snapshot small.
fn style_key(style: &Style) -> String {
    let mut hasher = DefaultHasher::new();
    serde_json::to_string(style)
        .unwrap_or_default()
        .hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

/// Refuses IronCalc's encoding of a workbook `size` bytes long past [`MAX_ENGINE_BYTES`].
pub(super) fn within_engine_bytes(size: usize) -> Result<(), SheetError> {
    let size = u64::try_from(size).unwrap_or(u64::MAX);
    match size > MAX_ENGINE_BYTES {
        true => Err(SheetError::TooLarge {
            what: ENGINE_BYTES.into(),
            size,
            limit: MAX_ENGINE_BYTES,
        }),
        false => Ok(()),
    }
}

/// Whether a cell of `sheet` names each of its shared formulas, by index.
fn named_formulas(sheet: &Worksheet) -> Vec<bool> {
    let mut named = vec![false; sheet.shared_formulas.len()];
    for (_, _, cell) in sheet.sheet_data.cells() {
        let index = cell
            .get_formula()
            .and_then(|index| usize::try_from(index).ok());
        if let Some(named) = index.and_then(|index| named.get_mut(index)) {
            *named = true;
        }
    }
    named
}

/// The shared formulas of `workbook` that no cell names, but those [`UNNAMED_FORMULA`] replaced.
fn unnamed_formulas(workbook: &Workbook) -> impl Iterator<Item = &str> {
    workbook.worksheets.iter().flat_map(|sheet| {
        sheet
            .shared_formulas
            .iter()
            .zip(named_formulas(sheet))
            .filter(|(formula, named)| !named && *formula != UNNAMED_FORMULA)
            .map(|(formula, _)| formula.as_str())
    })
}

/// Replaces each shared formula of `workbook` that no cell names with [`UNNAMED_FORMULA`].
fn replace_unnamed_formulas(workbook: &mut Workbook) {
    for sheet in &mut workbook.worksheets {
        let named = named_formulas(sheet);
        for (formula, named) in sheet.shared_formulas.iter_mut().zip(named) {
            if !named {
                UNNAMED_FORMULA.clone_into(formula);
            }
        }
    }
}

/// Refuses `workbook` when it holds more than [`MAX_CELLS`] cells, counting none past the first
/// one over.
fn within_cell_bound(workbook: &Workbook) -> Result<(), SheetError> {
    let cells = workbook
        .worksheets
        .iter()
        .flat_map(|sheet| sheet.sheet_data.cells())
        .take(MAX_CELLS + 1)
        .count();
    match cells > MAX_CELLS {
        true => Err(SheetError::TooManyCells),
        false => Ok(()),
    }
}

/// Refuses the first formula of `workbook` that `check` refuses in the form given, before IronCalc
/// parses any: those its cells share, in the form IronCalc keeps them, its defined names', in A1
/// as IronCalc's import wrote them again, and its conditional formats', as a save writes them,
/// never longer than the file holds them. A save may write the others longer, which
/// [`Book::savable`] checks.
fn check_formulas(
    workbook: &Workbook,
    check: impl Fn(&str, Form) -> Result<(), Excess>,
) -> Result<(), SheetError> {
    for name in &workbook.defined_names {
        check(&name.formula, Form::A1).map_err(|excess| excess.at(in_defined_name(&name.name)))?;
    }
    for sheet in &workbook.worksheets {
        for (index, shared) in sheet.shared_formulas.iter().enumerate() {
            check(shared, Form::Engine).map_err(|excess| refused_cell(sheet, index, excess))?;
        }
        for format in &sheet.conditional_formatting {
            for text in rule_formulas(&format.cf_rule) {
                check(text, Form::A1)
                    .map_err(|excess| excess.at(in_conditional_format(&sheet.name)))?;
            }
        }
    }
    Ok(())
}

/// The refusal naming the first cell of `sheet` that uses its shared formula `index`.
fn refused_cell(sheet: &Worksheet, index: usize, excess: Excess) -> SheetError {
    let cell = sheet
        .sheet_data
        .cells()
        .find(|(_, _, cell)| {
            cell.get_formula()
                .and_then(|formula| usize::try_from(formula).ok())
                == Some(index)
        })
        .map(|(row, column, _)| Rect::cell(row, column));
    excess.at(match cell {
        Some(cell) => named(&qualified(&sheet.name, &cell)),
        None => format!("a cell of sheet {}", named(&sheet.name)),
    })
}

/// The formulas a conditional format's rule holds, as a save writes them: an expression's
/// trimmed and without the `=` IronCalc keeps before it, which its import adds to what the file
/// holds.
pub(super) fn rule_formulas(rule: &CfRule) -> Vec<&str> {
    fn formula(value: &Cfvo) -> Option<&str> {
        match value {
            Cfvo::Formula(text) => Some(text),
            Cfvo::Min | Cfvo::Max | Cfvo::Number(_) | Cfvo::Percent(_) | Cfvo::Percentile(_) => {
                None
            }
        }
    }
    match rule {
        CfRule::CellIs {
            formula, formula2, ..
        } => [Some(formula.as_str()), formula2.as_deref()]
            .into_iter()
            .flatten()
            .collect(),
        CfRule::Formula { formula, .. } => {
            let formula = formula.trim();
            vec![formula.strip_prefix(FORMULA_START).unwrap_or(formula)]
        }
        CfRule::ColorScale { thresholds } => thresholds
            .iter()
            .filter_map(|threshold| formula(&threshold.cfvo))
            .collect(),
        CfRule::IconSet { thresholds, .. } => thresholds
            .iter()
            .filter_map(|threshold| formula(&threshold.cfvo))
            .collect(),
        CfRule::IconRating { thresholds, .. } => thresholds
            .iter()
            .filter_map(|(value, _)| formula(value))
            .collect(),
        CfRule::DataBar { min, max, .. } => [min, max]
            .into_iter()
            .flatten()
            .filter_map(formula)
            .collect(),
        CfRule::Text { .. }
        | CfRule::TimePeriod { .. }
        | CfRule::DuplicateValues { .. }
        | CfRule::UniqueValues { .. }
        | CfRule::Blanks { .. }
        | CfRule::NotBlanks { .. }
        | CfRule::Errors { .. }
        | CfRule::NoErrors { .. }
        | CfRule::AboveAverage { .. }
        | CfRule::BelowAverage { .. }
        | CfRule::Top10 { .. }
        | CfRule::Bottom10 { .. } => Vec::new(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use ironcalc::base::types::{Cell, DefinedName};
    use test_case::test_case;

    use super::*;
    use crate::code::sheet::archive::tests::{
        FORMULA_SHEET, FORMULA_SHEET_PART, TABLE_COLUMN_CELLS, TABLE_SHEET, with_book_markup,
        with_table, with_table_holding,
    };
    use crate::code::sheet::depth::BROWSER_FORMULA_DEPTH;
    use crate::code::sheet::engine::testing::{
        DEEP_CALLS, PAST_THE_VIEWER, SHALLOW, SHALLOW_RULE, SPILLED, on_job_stack, past_the_viewer,
    };
    use crate::code::sheet::formula::at_the_limit;

    const SHEET: &str = "Q1";
    /// The column `C` of the table `T`, which [`with_table`] puts on another sheet.
    const TABLE_COLUMN: &str = "T[C]";
    const DEFINED_NAME: &str = "Total";
    const UNKNOWN_LOCALE: &str = "xx";
    /// A locale whose decimal separator is a comma.
    const UNREAD_LOCALE: &str = "de";
    pub const LONG_TEXT_BYTES: usize = 1024 * 1024;
    const LONG_TEXT: &str = "x";
    const REPEAT_LONG_TEXT: &str = "=A1";
    const LONG_FORMAT_BYTES: usize = 4096;
    const LONG_FORMAT_DIGIT: &str = "0";
    /// The most arguments Excel takes in one function call.
    const EXCEL_ARGUMENTS: usize = 255;
    const SUMS: usize = 10;
    const EXPRESSION_START: &str = "LEN(\"";
    const EXPRESSION_END: &str = "\")>0";
    /// [`FORMULA_SHEET`]'s index, and a merge whose first cell covers the second.
    const FORMULA_SHEET_INDEX: u32 = 1;
    const MERGED: &str = "<mergeCells count=\"1\"><mergeCell ref=\"A1:B1\"/></mergeCells>";
    /// A defined name that IronCalc reads in place of a LAMBDA parameter spelled the same.
    const UNMASKED: &str = "tag";
    /// A defined name that calls itself, and a rule calling it deeper than any stack holds.
    const RECURSING: &str = "Recursing";
    const RECURSING_FORMULA: &str = "LAMBDA(n,IF(n=0,0,1+Recursing(n-1)))";
    const RECURSING_RULE: &str = "Recursing(1000000)>0";
    const UNMASKED_MARK: &str = "x";

    pub fn book(cells: &[(i32, i32, &str)]) -> Book {
        let mut book = Book::create(&[SHEET.to_owned()]).unwrap();
        for (row, column, input) in cells {
            book.set(0, *row, *column, &CellInput::Typed((*input).to_owned()))
                .unwrap();
        }
        book.evaluate().unwrap();
        book
    }

    /// A long text in A1, and below each other in column B, `copies` formulas that compute it,
    /// so the cells hold the text many times though the file holds it once.
    pub fn repeating(copies: usize) -> Book {
        let text = LONG_TEXT.repeat(LONG_TEXT_BYTES);
        let rows = 1..=i32::try_from(copies).unwrap();
        let cells: Vec<(i32, i32, &str)> = [(1, 1, text.as_str())]
            .into_iter()
            .chain(rows.map(|row| (row, 2, REPEAT_LONG_TEXT)))
            .collect();
        book(&cells)
    }

    /// Its locale is one IronCalc refuses as it models the workbook, so only a refusal before
    /// that names the cells.
    #[test]
    fn a_decoded_workbook_past_the_cell_bound_is_refused_before_ironcalc_models_it() {
        let mut workbook = book(&[]).model.workbook.clone();
        for row in 1..=i32::try_from(MAX_CELLS).unwrap() + 1 {
            workbook.worksheets[0]
                .sheet_data
                .set_cell(row, 1, Cell::NumberCell { v: 1.0, s: 0 });
        }
        workbook.settings.locale = UNKNOWN_LOCALE.to_owned();
        assert_eq!(
            Book::from_bytes(&bitcode::encode(&workbook)).err(),
            Some(SheetError::TooManyCells)
        );
    }

    #[test]
    fn a_snapshot_refuses_cells_whose_text_passes_the_bound_together() {
        let copies = MAX_CELL_TEXT_BYTES / (2 * LONG_TEXT_BYTES) + 1;
        assert_eq!(
            repeating(copies).snapshot(),
            Err(SheetError::TooMuchCellText)
        );
    }

    #[test]
    fn a_long_number_format_keys_a_cell_style_in_a_few_bytes() {
        let mut book = book(&[(1, 1, "1")]);
        let format = Format {
            number: Some(LONG_FORMAT_DIGIT.repeat(LONG_FORMAT_BYTES)),
            ..Format::default()
        };
        book.format(0, 1, 1, &format).unwrap();
        let style = book.state(0, 1, 1).unwrap().style;
        assert!(!style.is_empty());
        assert!(style.len() < LONG_FORMAT_BYTES, "{style}");
    }

    #[test_case("1200", Computed::Number(1200.0) ; "number")]
    #[test_case("Rent", Computed::Text("Rent".to_owned()) ; "text")]
    #[test_case("'0042", Computed::Text("0042".to_owned()) ; "quote_prefix_keeps_text")]
    #[test_case("TRUE", Computed::Bool(true) ; "boolean")]
    #[test_case("=1/0", Computed::Error("#DIV/0!".to_owned()) ; "error")]
    #[test_case("=SUM(2,3)*2", Computed::Number(10.0) ; "formula")]
    fn typed_input_computes_like_a_spreadsheet(input: &str, value: Computed) {
        let book = book(&[(1, 1, input)]);
        assert_eq!(book.state(0, 1, 1).unwrap().value, value);
    }

    #[test]
    fn numbers_hold_every_bit_of_each_number_and_nothing_else() {
        let book = book(&[
            (1, 1, "=0.1+0.2"),
            (1, 2, "0.3"),
            (2, 1, "TRUE"),
            (2, 2, "0.3 apples"),
        ]);
        let mut numbers = book.numbers();
        numbers.sort_by_key(|number| (number.row, number.column));
        assert_eq!(
            numbers,
            [
                CellNumber {
                    sheet: 0,
                    row: 1,
                    column: 1,
                    value: 0.1 + 0.2
                },
                CellNumber {
                    sheet: 0,
                    row: 1,
                    column: 2,
                    value: 0.3
                },
            ]
        );
        assert_ne!(numbers[0].value, numbers[1].value);
    }

    #[test]
    fn a_formula_follows_the_cells_it_reads() {
        let mut book = book(&[(1, 1, "2"), (2, 1, "=A1*3")]);
        book.set(0, 1, 1, &CellInput::Number(5.0)).unwrap();
        book.evaluate().unwrap();
        let state = book.state(0, 2, 1).unwrap();
        assert_eq!(state.input, "=A1*3");
        assert_eq!(state.value, Computed::Number(15.0));
    }

    #[test]
    fn a_saved_workbook_loads_back() {
        let mut book = book(&[(1, 1, "Total"), (1, 2, "=2+2")]);
        book.format(
            0,
            1,
            2,
            &Format {
                number: Some("#,##0.00".to_owned()),
                bold: Some(true),
                ..Format::default()
            },
        )
        .unwrap();
        let loaded = Book::load(&book.save().unwrap()).unwrap();
        assert_eq!(loaded.sheet_names(), [SHEET]);
        assert_eq!(loaded.snapshot().unwrap(), book.snapshot().unwrap());
        assert_eq!(loaded.state(0, 1, 2).unwrap().shown, "4.00");
        assert!(loaded.dropped().is_empty());
    }

    #[test]
    fn engine_bytes_load_back() {
        let book = book(&[(1, 1, "2"), (2, 1, "=A1*3")]);
        let loaded = Book::from_bytes(&book.to_bytes()).unwrap();
        assert_eq!(loaded.snapshot().unwrap(), book.snapshot().unwrap());
    }

    /// No file bounded how long the formula runs, so its length counts as IronCalc keeps it.
    #[test]
    fn engine_bytes_holding_a_formula_past_the_length_limit_are_refused() {
        let mut workbook = book(&[(1, 1, "=1")]).model.workbook.clone();
        workbook.worksheets[0].shared_formulas[0] =
            format!("{}1", "1+".repeat(formula::MAX_FORMULA_CHARS / 2));
        assert_eq!(
            Book::from_bytes(&bitcode::encode(&workbook)).err(),
            Some(SheetError::FormulaTooLong(qualified(
                SHEET,
                &Rect::cell(1, 1)
            )))
        );
    }

    #[test]
    fn engine_bytes_that_do_not_decode_are_refused() {
        assert!(matches!(
            Book::from_bytes(b"not a workbook"),
            Err(SheetError::Engine(_))
        ));
    }

    #[test_case(&["Q1", "Q2"], &["Q1", "Q2"] ; "named")]
    #[test_case(&[], &["Sheet1"] ; "default")]
    fn a_new_workbook_has_its_sheets(sheets: &[&str], expected: &[&str]) {
        let sheets: Vec<String> = sheets.iter().map(|name| (*name).to_owned()).collect();
        assert_eq!(Book::create(&sheets).unwrap().sheet_names(), expected);
    }

    #[test_case("q2", 1 ; "in_another_case")]
    #[test_case("ä", 2 ; "in_another_case_of_a_letter_outside_ascii")]
    fn a_sheet_is_found_by_its_name_in_any_case(name: &str, index: u32) {
        let sheets = ["Q1".to_owned(), "Q2".to_owned(), "Ä".to_owned()];
        assert_eq!(Book::create(&sheets).unwrap().sheet(Some(name)), Ok(index));
    }

    /// A workbook whose cell CV1000, 997 rows down and 98 columns right of B3, holds `formula` as
    /// its file does.
    fn holding_formula(formula: &str) -> Vec<u8> {
        archive::tests::with_rows(&format!(
            "<row r=\"1000\"><c r=\"CV1000\"><f>{formula}</f></c></row>"
        ))
    }

    /// A chain of powers within Excel's limits as written, nested past them as IronCalc keeps it:
    /// `2^2^2` as `(2^2)^2`, one level for each power but the last.
    fn power_chain() -> String {
        vec!["2"; formula::MAX_FORMULA_NESTING + 3].join("^")
    }

    fn too_deep_at(row: i32, column: i32) -> SheetError {
        SheetError::FormulaTooDeep(qualified(SHEET, &Rect::cell(row, column)))
    }

    #[test]
    fn a_power_chain_nested_past_the_limit_once_loaded_is_refused_on_open() {
        assert_eq!(
            Book::load(&holding_formula(&power_chain())).err(),
            Some(too_deep_at(1000, 100))
        );
    }

    #[test]
    fn a_power_chain_nested_past_the_limit_once_kept_is_refused_on_set() {
        let mut book = book(&[]);
        let typed = CellInput::Typed(format!("={}", power_chain()));
        assert_eq!(book.set(0, 1, 1, &typed), Err(too_deep_at(1, 1)));
    }

    /// A workbook whose defined name [`DEFINED_NAME`] holds `formula` as its file does.
    fn naming(formula: &str) -> Vec<u8> {
        with_book_markup(&format!(
            "<definedNames><definedName name=\"{DEFINED_NAME}\">{formula}</definedName></definedNames>"
        ))
    }

    /// [`TABLE_COLUMN`] as a save writes it from another sheet: the cells it covers, named with
    /// the table's sheet.
    fn table_column_written() -> String {
        format!("'{TABLE_SHEET}'!{TABLE_COLUMN_CELLS}")
    }

    /// A formula the file holds in exactly as many characters as the limit lets in, which IronCalc
    /// keeps and a save writes longer: with quotes around a sheet name that also names a cell, in
    /// a cell or in a defined name, parentheses around what a power raises, a number in all its
    /// digits, or a table's column on another sheet as the cells it covers, named with that
    /// sheet. It opens, and a save is refused, naming where the formula is.
    #[test_case(holding_formula, "Q1!B3", "'Q1'!B3", &qualified(SHEET, &Rect::cell(1000, 100)) ; "quotes_around_a_sheet_name")]
    #[test_case(holding_formula, "2^2^2", "(2^2)^2", &qualified(SHEET, &Rect::cell(1000, 100)) ; "parentheses_around_a_power")]
    #[test_case(holding_formula, "1E+15", "1000000000000000", &qualified(SHEET, &Rect::cell(1000, 100)) ; "a_number_in_all_its_digits")]
    #[test_case(naming, "Q1!B3", "'Q1'!B3", &in_defined_name(DEFINED_NAME) ; "quotes_around_a_sheet_name_in_a_defined_name")]
    #[test_case(with_table, TABLE_COLUMN, &table_column_written(), &qualified(FORMULA_SHEET, &Rect::cell(1, 1)) ; "a_table_column_on_another_sheet")]
    fn a_formula_at_the_limit_that_ironcalc_keeps_longer_opens(
        holding: fn(&str) -> Vec<u8>,
        term: &str,
        written: &str,
        at: &str,
    ) {
        on_job_stack(|| {
            let held = at_the_limit(term);
            let book = Book::load(&holding(held.trim_start_matches(FORMULA_START))).unwrap();
            let grown = held.matches(term).count() * (written.len() - term.len());
            assert_eq!(
                book.savable(),
                Err(SheetError::FormulaWrittenTooLong {
                    at: at.to_owned(),
                    chars: formula::MAX_FORMULA_CHARS + grown,
                })
            );
            assert_eq!(
                Book::from_bytes(&book.to_bytes()).err(),
                book.savable_by_viewer().err()
            );
        });
    }

    /// IronCalc empties a cell a merge covers but keeps its shared formula, here one the file
    /// holds at the limit and IronCalc keeps longer, which no cell names then.
    #[test]
    fn the_formula_of_a_covered_merged_cell_never_refuses_a_save() {
        let held = at_the_limit(TABLE_COLUMN);
        let cell = format!(
            "<c r=\"B1\"><f>{}</f></c>",
            held.trim_start_matches(FORMULA_START)
        );
        let book = Book::load(&with_table_holding(&cell, MERGED)).unwrap();
        assert_eq!((book.savable(), book.savable_by_viewer()), (Ok(()), Ok(())));
        Book::from_bytes(&book.to_bytes()).unwrap().save().unwrap();
    }

    /// IronCalc keeps the shared formula a cell held once the cell changes, as does the web
    /// viewer's engine, which hands the formula back with its edit.
    #[test_case(CellInput::Clear ; "cleared")]
    #[test_case(CellInput::Typed("=1".to_owned()) ; "edited")]
    fn a_formula_too_long_to_save_never_refuses_a_save_once_its_cell_changes(input: CellInput) {
        on_job_stack(|| {
            let held = at_the_limit(TABLE_COLUMN);
            let mut book = Book::load(&with_table(held.trim_start_matches(FORMULA_START))).unwrap();
            assert!(book.savable().is_err());
            book.set(FORMULA_SHEET_INDEX, 1, 1, &input).unwrap();
            let viewed = book.to_bytes();
            assert_eq!(
                unnamed_formulas(&bitcode::decode(&viewed).unwrap()).count(),
                0
            );
            let edited = bitcode::encode(&book.model.workbook);
            for bytes in [viewed, edited] {
                Book::from_bytes(&bytes).unwrap().save().unwrap();
            }
        });
    }

    /// The same formulas one character past the limit as the file holds them are refused on
    /// open.
    #[test_case(naming, "Q1!B3", &in_defined_name(DEFINED_NAME) ; "in_a_defined_name")]
    #[test_case(with_table, TABLE_COLUMN, &format!("cell A1 of {FORMULA_SHEET_PART}") ; "a_table_column_on_another_sheet")]
    fn a_formula_past_the_limit_as_the_file_holds_it_is_refused_on_open(
        holding: fn(&str) -> Vec<u8>,
        term: &str,
        at: &str,
    ) {
        let held = format!("{}1", at_the_limit(term));
        assert_eq!(
            Book::load(&holding(held.trim_start_matches(FORMULA_START))).err(),
            Some(SheetError::FormulaTooLong(at.to_owned()))
        );
    }

    /// `LEN("xx…")>0` in `chars` characters.
    fn expression(chars: usize) -> String {
        let text = "x".repeat(chars - EXPRESSION_START.len() - EXPRESSION_END.len());
        format!("{EXPRESSION_START}{text}{EXPRESSION_END}")
    }

    /// A conditional format's expression the file holds in exactly as many characters as the limit
    /// lets in, which IronCalc keeps with an `=` before it: the workbook opens, and a save writes
    /// the expression as the file held it.
    #[test]
    fn a_conditional_format_at_the_limit_opens_and_saves_as_it_was() {
        let expression = expression(formula::MAX_FORMULA_CHARS);
        let book = Book::load(&archive::tests::with_markup(&format!(
            "<conditionalFormatting sqref=\"A1\"><cfRule type=\"expression\" priority=\"1\"><formula>{expression}</formula></cfRule></conditionalFormatting>"
        )))
        .unwrap();
        assert_eq!(book.savable(), Ok(()));
        let saved = Book::load(&book.save().unwrap()).unwrap();
        let rules = &saved.model.workbook.worksheets[0].conditional_formatting;
        assert_eq!(rule_formulas(&rules[0].cf_rule), [expression.as_str()]);
    }

    /// IronCalc reads text after a sign as a formula unless the rest, trimmed, parses as a finite
    /// number, however long.
    #[test_case(&format!("-{}1", "0".repeat(formula::MAX_FORMULA_CHARS)) ; "after_a_minus")]
    #[test_case(&format!("+ 0.{} ", "5".repeat(formula::MAX_FORMULA_CHARS)) ; "in_spaces_after_a_plus")]
    fn a_long_number_after_a_sign_is_set_as_no_formula(typed: &str) {
        let mut book = book(&[]);
        book.set(0, 1, 1, &CellInput::Typed(typed.to_owned()))
            .unwrap();
        assert_eq!(book.kept_formula(0, 1, 1), None);
    }

    #[test]
    fn a_long_formula_full_of_references_opens_saves_unchanged_and_reopens() {
        let sum = format!("SUM({})", vec!["B3"; EXCEL_ARGUMENTS].join(","));
        let formula = vec![sum; SUMS].join("+");
        assert!(formula.len() <= formula::MAX_FORMULA_CHARS);
        let opened = Book::load(&holding_formula(&formula)).unwrap();
        let saved = Book::from_bytes(&opened.to_bytes())
            .unwrap()
            .save()
            .unwrap();
        let reopened = Book::load(&saved).unwrap();
        assert_eq!(
            reopened.state(0, 1000, 100).unwrap().input,
            format!("={formula}")
        );
    }

    /// The web viewer's copy of [`past_the_viewer`] holds the values of the cells whose formulas
    /// its engine refuses, the cells an array formula fills included, keeps every other formula,
    /// defined name and conditional format, and names what it left out.
    #[test]
    fn the_web_viewers_copy_holds_values_in_place_of_what_its_engine_refuses() {
        let book = Book::load(&past_the_viewer()).unwrap();
        let copy = book.browser_copy().unwrap().unwrap();
        assert_eq!(
            copy.notice,
            format!("{COPY_NOTICE} {PAST_THE_VIEWER}. {COPY_KEPT}")
        );
        let copied = Book::from_bytes(&copy.encoded).unwrap();
        assert_eq!(depth::refused(&copied.model), []);
        let deep = BROWSER_FORMULA_DEPTH + 1;
        let cells = [
            (1, 1, deep.to_string(), false),
            (2, 1, BROWSER_FORMULA_DEPTH.to_string(), true),
            (3, 1, DEEP_CALLS.to_string(), false),
            (4, 1, (DEEP_CALLS + 1).to_string(), true),
            (1, 2, (deep + 1).to_string(), false),
            (SPILLED, 2, (deep + 2).to_string(), false),
        ];
        let workbook = &copied.model.workbook;
        for (row, column, value, formula) in cells {
            let kept = copied.model.get_cell_formula(0, row, column).unwrap();
            let spilled = workbook.worksheets[0]
                .cell(row, column)
                .is_some_and(|cell| matches!(*cell, Cell::SpillCell { .. }));
            assert_eq!(
                (copied.shown(0, row, column), kept.is_some(), spilled),
                (value, formula, false),
                "{row}:{column}"
            );
        }
        let names: Vec<&str> = workbook
            .defined_names
            .iter()
            .map(|defined| defined.name.as_str())
            .collect();
        assert_eq!(names, [SHALLOW]);
        let rules: Vec<Vec<&str>> = workbook.worksheets[0]
            .conditional_formatting
            .iter()
            .map(|format| rule_formulas(&format.cf_rule))
            .collect();
        assert_eq!(rules, [[SHALLOW_RULE]]);
    }

    #[test]
    fn a_workbook_the_web_viewers_engine_takes_needs_no_copy() {
        assert!(book(&[(1, 1, "=SUM(1)")]).browser_copy().unwrap().is_none());
    }

    #[test_case("en-GB", false ; "a decimal point")]
    #[test_case(UNREAD_LOCALE, true ; "a decimal comma")]
    fn a_workbook_is_a_read_only_copy_as_it_is_only_while_its_locale_reads_typed_formulas_with(
        locale: &str,
        copied: bool,
    ) {
        let mut book = book(&[(1, 1, "=SUM(1)")]);
        book.model().workbook.settings.locale = locale.to_owned();
        let copy = book.browser_copy().unwrap();
        assert_eq!(
            copy.map(|copy| (copy.encoded == book.to_bytes(), copy.notice)),
            copied.then(|| (
                true,
                format!(
                    "{LOCALE_NOTICE} {}. {LOCALE_READ_ONLY} {DISK_UNCHANGED}",
                    crate::code::sheet::named(locale)
                )
            ))
        );
    }

    /// The engine evaluates a copy as it opens it, whatever its locale, so the copy of a
    /// workbook in a locale the viewer can't read leaves out what that engine refuses too.
    #[test]
    fn a_workbook_in_a_locale_the_viewer_cant_read_leaves_out_what_its_engine_refuses() {
        let mut book = Book::load(&past_the_viewer()).unwrap();
        book.model().workbook.settings.locale = UNREAD_LOCALE.to_owned();
        let copy = book.browser_copy().unwrap().unwrap();
        assert_eq!(
            copy.notice,
            format!(
                "{LOCALE_NOTICE} {}. {LOCALE_READ_ONLY} {COPY_NOTICE} {PAST_THE_VIEWER}. {COPY_KEPT}",
                crate::code::sheet::named(UNREAD_LOCALE)
            )
        );
        let copied = Book::from_bytes(&copy.encoded).unwrap();
        assert_eq!(depth::refused(&copied.model), []);
        let workbook = &copied.model.workbook;
        let rules: Vec<Vec<&str>> = workbook.worksheets[0]
            .conditional_formatting
            .iter()
            .map(|format| rule_formulas(&format.cf_rule))
            .collect();
        assert_eq!(
            (workbook.settings.locale.as_str(), rules),
            (UNREAD_LOCALE, vec![vec![SHALLOW_RULE]])
        );
    }

    /// A workbook of [`SHEET`] with the global defined names `names`, each with its formula, and
    /// `cells` typed in, computed.
    fn with_names(names: &[(String, String)], cells: &[(i32, i32, &str)]) -> Book {
        let mut model = Model::new_empty(BOOK_NAME, LOCALE, TIMEZONE, LANGUAGE).unwrap();
        model.rename_sheet_by_index(0, SHEET).unwrap();
        let mut workbook = model.workbook.clone();
        for (name, formula) in names {
            workbook.defined_names.push(DefinedName {
                name: name.clone(),
                formula: formula.clone(),
                sheet_id: None,
            });
        }
        let mut model = Model::from_workbook(workbook, LANGUAGE).unwrap();
        for (row, column, input) in cells {
            model
                .set_user_input(0, *row, *column, (*input).to_owned())
                .unwrap();
        }
        let mut book = Book::of(model, Vec::new());
        book.evaluate().unwrap();
        book
    }

    /// `count` defined names: one that calls itself, then each taking the one before as a
    /// parameter and calling it, which IronCalc reads as a parameter only once that name is gone.
    fn unmasking(count: usize) -> Vec<(String, String)> {
        let names: Vec<String> = (1..=count)
            .map(|at| format!("{UNMASKED}_{}", UNMASKED_MARK.repeat(at)))
            .collect();
        names
            .iter()
            .enumerate()
            .map(|(at, name)| {
                let formula = match at {
                    0 => format!("LAMBDA(n,IF(n=0,0,1+{name}(n-1)))"),
                    _ => {
                        let before = &names[at - 1];
                        format!("LAMBDA({before},{before}({before}))")
                    }
                };
                (name.clone(), formula)
            })
            .collect()
    }

    #[test]
    fn the_web_viewers_copy_is_measured_again_once_a_name_it_left_out_is_gone() {
        let names = [(
            UNMASKED.to_owned(),
            format!("LAMBDA(n,IF(n=0,0,1+{UNMASKED}(n-1)))"),
        )];
        let calls =
            format!("=LET(f,LAMBDA({UNMASKED},n,IF(n=0,0,1+{UNMASKED}({UNMASKED},n-1))),f(f,200))");
        let book = with_names(&names, &[(1, 1, &calls)]);
        let copy = book.browser_copy().unwrap().unwrap();
        assert_eq!(
            copy.notice,
            format!("{COPY_NOTICE} the defined name {UNMASKED}, {SHEET}!A1. {COPY_KEPT}")
        );
        let copied = Book::from_bytes(&copy.encoded).unwrap();
        assert_eq!(depth::refused(&copied.model), []);
        assert_eq!(copied.model.get_cell_formula(0, 1, 1).unwrap(), None);
    }

    #[test_case(MAX_COPY_PASSES, true ; "within_the_passes")]
    #[test_case(MAX_COPY_PASSES + 1, false ; "past_them")]
    fn the_web_viewers_copy_keeps_every_value_past_its_passes(names: usize, formulas_kept: bool) {
        let book = with_names(&unmasking(names), &[(1, 1, "=1+1")]);
        let copy = book.browser_copy().unwrap().unwrap();
        let copied = Book::from_bytes(&copy.encoded).unwrap();
        assert_eq!(depth::refused(&copied.model), []);
        assert_eq!(copied.model.workbook.defined_names, []);
        assert_eq!(
            (
                copied.shown(0, 1, 1),
                copied.model.get_cell_formula(0, 1, 1).unwrap().is_some()
            ),
            ("2".to_owned(), formulas_kept)
        );
        let kept = match formulas_kept {
            true => COPY_KEPT,
            false => COPY_VALUES,
        };
        assert!(copy.notice.ends_with(kept), "{}", copy.notice);
    }

    /// Measuring a workbook evaluates none of its conditional formats: this one would end the
    /// process.
    #[test]
    fn the_web_viewers_measure_evaluates_no_conditional_format() {
        let mut workbook = book(&[]).model.workbook;
        workbook.defined_names.push(DefinedName {
            name: RECURSING.to_owned(),
            formula: RECURSING_FORMULA.to_owned(),
            sheet_id: None,
        });
        workbook.worksheets[0]
            .conditional_formatting
            .push(ConditionalFormatting {
                range: "A1".to_owned(),
                cf_rule: CfRule::Formula {
                    formula: RECURSING_RULE.to_owned(),
                    dxf_id: 0,
                    stop_if_true: false,
                },
                priority: 1,
            });
        assert_eq!(
            refused_unevaluated(&workbook).unwrap(),
            [
                Refused::Name {
                    name: RECURSING.to_owned(),
                    sheet_id: None,
                },
                Refused::Format { sheet: 0, index: 0 },
            ]
        );
    }

    #[test]
    fn a_notice_counts_the_formulas_past_the_first_it_names() {
        let refused: Vec<Refused> = (1..=MAX_NOTED_REFUSED + 2)
            .map(|row| Refused::Cell {
                sheet: 0,
                row: row as i32,
                column: 1,
            })
            .collect();
        assert_eq!(
            Noted::of(&refused, &book(&[]).model.workbook).to_string(),
            "Q1!A1, Q1!A2, Q1!A3, Q1!A4, Q1!A5, and 2 more"
        );
    }

    #[test_case("#ff0000", true ; "hex")]
    #[test_case("red", false ; "name")]
    #[test_case("#ff00", false ; "short")]
    fn colors_are_hex(color: &str, accepted: bool) {
        assert_eq!(rgb(color).is_ok(), accepted);
    }
}
