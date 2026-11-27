//! Spreadsheets for the `sheet` module: `.xlsx` workbooks computed with IronCalc, the grid text a
//! write takes, and the cell diff that tells one side what the other changed.

pub mod address;
pub mod archive;
pub mod book;
pub mod depth;
pub mod diff;
pub mod edit;
pub mod engine;
pub mod formula;
pub mod grid;
pub mod output;
pub mod versions;
mod written;

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use caudra_files::fs::confined;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::background_reminder::quote;
use crate::code::gateway::MAX_RESULT_BYTES;
use formula::{MAX_FORMULA_CHARS, MAX_FORMULA_NESTING};

pub use book::Book;
pub use output::{SheetAction, SheetCell, SheetOutput, SheetPreview};
pub use versions::{SheetVersions, retraced};

const WORKBOOK: &str = "the workbook";
pub const XLSX_EXTENSION: &str = "xlsx";
const ODS_EXTENSION: &str = "ods";
/// The most bytes a path, a sheet name or other text of a workbook takes in a call's text or a
/// reminder, quotes and escapes included.
const MAX_QUOTED_BYTES: usize = 1024;
/// What a sheet name, an address or a part's name may hold besides ASCII letters and digits and
/// still show bare.
const PLAIN_MARKS: [char; 6] = ['_', '.', '!', ':', '$', '/'];

/// The largest workbook file a call reads or writes: the workbench's file bound, so a workbook
/// the agent can edit is one the web workbench can read and save too.
pub const MAX_FILE_BYTES: u64 = confined::MAX_FILE_BYTES;
/// The most a workbook's parts may unpack to, together.
pub const MAX_UNPACKED_BYTES: u64 = 200 * 1024 * 1024;
/// The largest workbook in IronCalc's own encoding that a save takes. An encoding is smaller than
/// the unpacked parts it came from, so this bound refuses no workbook the others let open.
pub const MAX_ENGINE_BYTES: u64 = MAX_UNPACKED_BYTES;
/// The most parts a workbook archive may hold.
pub const MAX_PARTS: usize = 10_000;
/// The most cells a workbook may hold, which bounds every recalculation.
pub const MAX_CELLS: usize = 200_000;
/// The largest grid text one write takes.
pub const MAX_GRID_BYTES: usize = 1024 * 1024;
/// The most cells one call may change.
pub const MAX_EDIT_CELLS: usize = 20_000;
/// The longest number format Excel takes.
pub const MAX_NUMBER_FORMAT_CHARS: usize = 255;
/// The most sheets a new workbook starts with: Excel's cap for a new workbook. IronCalc takes
/// longer to add each sheet the more there are.
pub const MAX_NEW_SHEETS: usize = 255;
/// The longest sheet name a new workbook takes: Excel's limit. A workbook another program wrote
/// may hold longer names.
pub const MAX_NEW_SHEET_NAME_CHARS: usize = 31;
/// The most cells one read returns.
pub const MAX_READ_CELLS: usize = 5_000;
/// The most text the cells of one read may hold, values and formulas together: no more than a
/// snippet can receive.
pub const MAX_READ_BYTES: usize = MAX_RESULT_BYTES;
/// The most text a workbook's cells may hold together, as typed, computed and shown, for a call
/// to compare one version of them with another.
pub const MAX_CELL_TEXT_BYTES: usize = 64 * 1024 * 1024;

/// Why a call or a conversion refused a workbook. It crosses from the sheet engine's process to
/// the one that asked, so each variant keeps what it says.
#[derive(Debug, Error, PartialEq, Eq, Serialize, Deserialize)]
pub enum SheetError {
    #[error("{what} is {size} bytes, over the {limit}-byte limit")]
    TooLarge {
        what: Cow<'static, str>,
        size: u64,
        limit: u64,
    },
    #[error("the workbook unpacks to more than {MAX_UNPACKED_BYTES} bytes")]
    Unpacked,
    #[error("the workbook has more than {MAX_PARTS} parts")]
    TooManyParts,
    #[error("the workbook has more than {MAX_CELLS} cells")]
    TooManyCells,
    #[error("one call may change at most {MAX_EDIT_CELLS} cells")]
    TooManyEdits,
    #[error("a number format holds at most {MAX_NUMBER_FORMAT_CHARS} characters, as in Excel")]
    NumberFormatTooLong,
    #[error("a new workbook starts with at most {MAX_NEW_SHEETS} sheets, as in Excel")]
    TooManySheets,
    #[error(
        "{} is not a sheet name Excel takes: a name holds 1 to {MAX_NEW_SHEET_NAME_CHARS} characters, none of them \\ / * ? : [ ], and does not start or end with '",
        quoted(.0)
    )]
    SheetName(String),
    #[error(
        "the sheet name {} comes twice; names that differ only in case name one sheet",
        quoted(.0)
    )]
    SameSheetName(String),
    #[error(
        "a read returns at most {MAX_READ_CELLS} cells; {} has {cells}. Read a smaller range",
        named(range)
    )]
    TooManyReadCells { range: String, cells: u64 },
    #[error(
        "the cells of {} hold more than {MAX_READ_BYTES} bytes of text, more than a snippet can receive. Read a smaller range",
        named(.0)
    )]
    TooMuchReadText(String),
    #[error(
        "the workbook's cells hold more than {MAX_CELL_TEXT_BYTES} bytes of text, more than sheet can compare"
    )]
    TooMuchCellText,
    #[error("not a readable .xlsx workbook: {}", quoted(.0))]
    Archive(String),
    #[error("the spreadsheet engine refused: {}", quoted(.0))]
    Engine(String),
    #[error("{} is not a cell or range: {reason}", named(text))]
    Address {
        text: String,
        reason: Cow<'static, str>,
    },
    /// Where the formula is, as prose shows it.
    #[error(
        "the formula in {0} is longer than {MAX_FORMULA_CHARS} characters, Excel's limit for one formula"
    )]
    FormulaTooLong(String),
    /// Where the formula is, as prose shows it, and its characters as a save writes it.
    #[error(
        "the formula in {at} is {chars} characters as a save writes it, longer than {MAX_FORMULA_CHARS}, Excel's limit for one formula"
    )]
    FormulaWrittenTooLong { at: String, chars: usize },
    /// Where the formula is, as prose shows it.
    #[error(
        "the formula in {0} nests parentheses and braces more than {MAX_FORMULA_NESTING} levels deep, Excel's limit for one formula"
    )]
    FormulaTooDeep(String),
    #[error("computing the workbook took longer than the {0}-second limit. Nothing was changed")]
    TimeLimit(u64),
    #[error(
        "computing the workbook needed more memory than the engine could get within its {0} MiB limit. Nothing was changed"
    )]
    MemoryLimit(u64),
    #[error(
        "a formula recursed too deep for the spreadsheet engine, which ran out of stack. Nothing was changed"
    )]
    StackOverflow,
    #[error("the spreadsheet engine stopped without an answer: {0}")]
    EngineFailed(String),
    #[error(
        "the spreadsheet engine stayed busy with other workbooks. Nothing was changed; try again shortly"
    )]
    Busy,
    #[error("the call was cancelled; nothing was written")]
    Cancelled,
    #[error(
        "the Caudra binary on disk is missing or a different version from the one running. Restart Caudra to compute workbooks"
    )]
    Restart,
    #[error("grid text: {0}")]
    Grid(String),
    /// The name a call gave, and the names of the workbook's sheets as prose shows them.
    #[error("the workbook has no sheet named {}; it has {}", quoted(.0), .1)]
    NoSheet(String, String),
    #[error("{} does not exist; create it with sheet.create", quoted(.0))]
    Missing(String),
    #[error("{} already exists; open it with sheet.open", quoted(.0))]
    Exists(String),
    #[error(
        "{} is an OpenDocument spreadsheet, which sheet cannot read yet. Convert it to .xlsx first, for example with `soffice --headless --convert-to xlsx`",
        quoted(.0)
    )]
    Ods(String),
    #[error("{} is not an .xlsx workbook", quoted(.0))]
    NotXlsx(String),
    #[error("{} is not a regular file", quoted(.0))]
    NotAFile(String),
    #[error(
        "rows of sheet {} were inserted or deleted since the version this call started from, so its addresses may name other cells now. Nothing was written; read the sheet again and retry",
        named(.0)
    )]
    Moved(String),
    #[error(
        "the first sheet of the version this call started from was removed since, or renamed or reordered in a way that does not show which sheet it became. An address without a sheet name may mean another sheet now. Nothing was written; read the workbook again and retry"
    )]
    FirstSheetLost,
    #[error(
        "sheet {} was renamed or reordered since the version this call started from, in a way that does not show which sheet it was then, so the call cannot tell what changed in it. Nothing was written; read the workbook again and retry",
        named(.0)
    )]
    Unfollowed(String),
    #[error(
        "the file changed since the version this call started from, and that version is no longer stored. Nothing was written; open the file again with sheet.open and retry"
    )]
    UnknownBase,
    /// The formulas, as prose names them.
    #[error(
        "the web viewer shows this workbook read-only and cannot save over it, as its engine cannot compute the formulas of {0}. Edit it with the sheet module or another program"
    )]
    ViewerReadOnly(String),
    #[error("{0}")]
    Invalid(String),
    /// What the system said, which may name a path.
    #[error("a file operation failed: {}", quoted(.0))]
    Io(String),
}

impl From<io::Error> for SheetError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Text of a workbook, or a path, as a call's text or a reminder shows it: quoted and escaped, so
/// it reads as data and can neither close a reminder nor start a line, and bounded.
pub fn quoted(text: &str) -> String {
    quote(text, MAX_QUOTED_BYTES)
}

/// A sheet name, an address or a part's name as a call's text or a reminder shows it: bare when it
/// holds only ASCII letters, digits and [`PLAIN_MARKS`], else [`quoted`].
pub fn named(text: &str) -> String {
    let plain = !text.is_empty()
        && text.len() <= MAX_QUOTED_BYTES
        && text
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || PLAIN_MARKS.contains(&char));
    match plain {
        true => text.to_owned(),
        false => quoted(text),
    }
}

/// The bytes of the workbook at the absolute canonical `path`, opened once without following a
/// link or waiting for a FIFO's writer, and read no further than one byte past
/// [`MAX_FILE_BYTES`], so a file that grows while it is read is refused too.
pub fn read_workbook(path: &Path) -> Result<Vec<u8>, SheetError> {
    let file = open_workbook(path)?;
    let size = file.metadata()?.len();
    read_opened(file, size)
}

/// The bytes of the workbook `file`, whose metadata gave `size`, read as [`read_workbook`] reads.
pub fn read_opened(file: File, size: u64) -> Result<Vec<u8>, SheetError> {
    within_bound(size)?;
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or_default());
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    within_bound(bytes.len() as u64)?;
    Ok(bytes)
}

/// The workbook file at the absolute canonical `path`, opened without following a link or
/// waiting for a FIFO's writer.
pub fn open_workbook(path: &Path) -> Result<File, SheetError> {
    let shown = || path.display().to_string();
    confined::open_no_follow(path).map_err(|error| match error {
        confined::Error::Io(error) if error.kind() == io::ErrorKind::NotFound => {
            SheetError::Missing(shown())
        }
        confined::Error::Io(error) => SheetError::Io(error.to_string()),
        _ => SheetError::NotAFile(shown()),
    })
}

/// Refuses a path that names no `.xlsx` workbook, telling an OpenDocument spreadsheet apart.
pub fn require_xlsx(path: &Path) -> Result<(), SheetError> {
    let shown = path.display().to_string();
    match path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some(XLSX_EXTENSION) => Ok(()),
        Some(ODS_EXTENSION) => Err(SheetError::Ods(shown)),
        _ => Err(SheetError::NotXlsx(shown)),
    }
}

/// Refuses workbook bytes past [`MAX_FILE_BYTES`], which no call could read back once saved.
pub fn within_bound(size: u64) -> Result<(), SheetError> {
    match size > MAX_FILE_BYTES {
        true => Err(SheetError::TooLarge {
            what: WORKBOOK.into(),
            size,
            limit: MAX_FILE_BYTES,
        }),
        false => Ok(()),
    }
}
