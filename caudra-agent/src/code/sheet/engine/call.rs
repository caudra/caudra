//! An agent's `sheet` call as the engine runs it: everything the call computes from the workbook,
//! bounded to what the agent's process needs to write the file and tell the model.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::code::sheet::address::{Rect, qualified, shown_sheet};
use crate::code::sheet::book::Book;
use crate::code::sheet::diff::{BookDiff, ChangeKind, Computed, changes, diff};
use crate::code::sheet::edit::{self, Planned, Refused};
use crate::code::sheet::output::MAX_LISTED_CELLS;
use crate::code::sheet::{SheetCell, SheetError, SheetPreview, named, quoted};

/// The heading under which a call tells what the other side changed since the version it
/// started from.
pub const OTHER_SIDE: &str = "The file changed since the version you last saw";
/// What a read or an open tells after [`OTHER_SIDE`] when it cannot compare the two versions.
pub const UNCOMPARED: &str = "and the two versions could not be compared";
/// The cells one line of a call's note names before it counts the rest.
pub const MAX_NOTED_CELLS: usize = 5;

/// An agent's call on one workbook.
#[derive(Debug, Serialize, Deserialize)]
pub struct CallJob {
    pub act: Act,
    /// The sheet the call names, whose cells the preview shows; the first sheet when none.
    pub sheet: Option<String>,
    /// The workbook as the call named it, which a note tells the model to read.
    pub path: String,
    /// Whether the call writes the file it loads, rather than a copy of it.
    pub in_place: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Act {
    Open,
    /// Reads a range, or the cells the sheet uses.
    Read(Option<String>),
    Edit(Vec<Planned>),
}

/// What a call found and did.
#[derive(Debug, Serialize, Deserialize)]
pub struct Called {
    /// The workbook's features a save would drop.
    pub dropped: Vec<String>,
    pub sheets: Vec<String>,
    pub preview: Option<SheetPreview>,
    /// What the other side changed since the version the call started from, told for the model:
    /// none without that version or when nothing changed.
    pub theirs: Option<String>,
    pub outcome: Outcome,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Outcome {
    /// The range each sheet uses, none for an empty one.
    Opened(Vec<Option<String>>),
    /// `{ range, values, formulas, errors }`.
    Read(Value),
    /// Nothing was edited: the file the call writes has features a save would drop.
    Lossy,
    /// Nothing was edited: rows moved in a sheet the call edits. The text says so, with what
    /// the other side changed.
    Moved(String),
    Edited(Edited),
}

/// What an edit did, each list cut to its first cells with a count of the rest.
#[derive(Debug, Serialize, Deserialize)]
pub struct Edited {
    /// The cells the call edited, leaving out those whose value only computed anew.
    pub edited: usize,
    /// The cells whose content, value or formatting changed.
    pub changed: Vec<SheetCell>,
    pub more: usize,
    /// The changed cells that compute to an error, as `Q1!B3 "#DIV/0!"`.
    pub errors: Vec<String>,
    pub more_errors: usize,
    /// The cells left as the other side changed them first, as they are now.
    pub refused: Vec<SheetCell>,
    pub more_refused: usize,
}

/// Runs `job` on the workbook `current`, telling and merging with what changed since `base`.
/// Gives the `.xlsx` file an edit saved: none when it changed nothing in the file it loaded.
pub(super) fn run(
    job: CallJob,
    current: &[u8],
    base: Option<&[u8]>,
) -> Result<(Called, Option<Vec<u8>>), SheetError> {
    let mut book = Book::load(current)?;
    let dropped: Vec<String> = book.dropped().iter().map(ToString::to_string).collect();
    let (outcome, saved, theirs) = match job.act {
        Act::Open => (
            Outcome::Opened(used(&book)),
            None,
            told(&book, base, &job.path),
        ),
        Act::Read(range) => (
            Outcome::Read(edit::read(&book, range.as_deref())?),
            None,
            told(&book, base, &job.path),
        ),
        Act::Edit(_) if job.in_place && !dropped.is_empty() => (Outcome::Lossy, None, None),
        Act::Edit(edits) => edit_book(&mut book, &edits, base, &job.path, job.in_place)?,
    };
    let sheet = book.sheet(job.sheet.as_deref()).unwrap_or_default();
    let called = Called {
        dropped,
        sheets: book
            .sheet_names()
            .iter()
            .map(|name| shown_sheet(name).into_owned())
            .collect(),
        preview: SheetPreview::of(&book, sheet),
        theirs,
        outcome,
    };
    Ok((called, saved))
}

fn used(book: &Book) -> Vec<Option<String>> {
    (0..)
        .zip(book.sheet_names())
        .map(|(index, _)| book.used(index).map(|rect| rect.a1()))
        .collect()
}

/// What the other side changed in `book` since `base`, told for the model: none without a base
/// or when nothing changed, and why not when the two versions cannot be compared, so a read
/// still answers.
fn told(book: &Book, base: Option<&[u8]>, path: &str) -> Option<String> {
    let compared =
        Book::load(base?).and_then(|base| Ok(diff(&base.snapshot()?, &book.snapshot()?)));
    match compared {
        Ok(theirs) => rendered(&theirs, path),
        Err(error) => Some(format!("{OTHER_SIDE}, {UNCOMPARED}: {error}.")),
    }
}

fn rendered(theirs: &BookDiff, path: &str) -> Option<String> {
    (!theirs.is_empty()).then(|| theirs.render(OTHER_SIDE, path))
}

/// What an act did: its outcome, the `.xlsx` file an edit saved, and what the other side changed
/// since the base, told for the model.
type Acted = (Outcome, Option<Vec<u8>>, Option<String>);

/// Applies `edits` to `book`, merging with what changed since `base`.
fn edit_book(
    book: &mut Book,
    edits: &[Planned],
    base: Option<&[u8]>,
    path: &str,
    in_place: bool,
) -> Result<Acted, SheetError> {
    let before = book.snapshot()?;
    let theirs = match base {
        Some(base) => Some(diff(&Book::load(base)?.snapshot()?, &before)),
        None => None,
    };
    let told = theirs.as_ref().and_then(|theirs| rendered(theirs, path));
    let refused = match edit::apply(book, edits, theirs.as_ref()) {
        Err(error @ SheetError::Moved(_)) => {
            let message = match told {
                Some(told) => format!("{error}\n\n{told}"),
                None => error.to_string(),
            };
            return Ok((Outcome::Moved(message), None, None));
        }
        refused => refused?,
    };
    let ours = changes(&before, &book.snapshot()?);
    let saved = match ours.is_empty() && in_place {
        true => None,
        false => Some(super::reopenable(book.save()?)?),
    };
    Ok((Outcome::Edited(edited(book, &ours, &refused)), saved, told))
}

fn edited(book: &Book, ours: &BookDiff, refused: &[Refused]) -> Edited {
    let cells = ours.sheets.iter().flat_map(|sheet| {
        sheet
            .cells
            .iter()
            .map(move |cell| (sheet.name.as_str(), cell))
    });
    let errors = cells
        .clone()
        .filter_map(|(sheet, cell)| match &cell.after.as_ref()?.value {
            Computed::Error(code) => Some((sheet, cell, code)),
            _ => None,
        });
    let (changed, more) = first(cells.clone(), MAX_LISTED_CELLS);
    let (errors, more_errors) = first(errors, MAX_NOTED_CELLS);
    let (refused, more_refused) = first(refused.iter(), MAX_LISTED_CELLS);
    Edited {
        edited: cells
            .filter(|(_, cell)| cell.kind != ChangeKind::Value)
            .count(),
        changed: changed
            .into_iter()
            .map(|(sheet, cell)| SheetCell::of(sheet, cell))
            .collect(),
        more,
        errors: errors
            .into_iter()
            .map(|(sheet, cell, code)| {
                format!(
                    "{} {}",
                    named(&qualified(sheet, &Rect::cell(cell.row, cell.column))),
                    quoted(code)
                )
            })
            .collect(),
        more_errors,
        refused: refused
            .into_iter()
            .map(|refused| refused_cell(book, refused))
            .collect(),
        more_refused,
    }
}

/// The first `limit` of `items`, and how many came after them.
fn first<T>(mut items: impl Iterator<Item = T>, limit: usize) -> (Vec<T>, usize) {
    let kept = items.by_ref().take(limit).collect();
    (kept, items.count())
}

fn refused_cell(book: &Book, refused: &Refused) -> SheetCell {
    SheetCell::at(
        &book.sheet_name(refused.sheet),
        refused.row,
        refused.column,
        ChangeKind::Content,
        book.state(refused.sheet, refused.row, refused.column)
            .as_ref(),
    )
}
