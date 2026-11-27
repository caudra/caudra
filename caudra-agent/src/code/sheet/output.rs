//! What a `sheet` call reports: the structured output a card, the web's live view and a session
//! replay read, kept serde-stable because sessions store it.
//!
//! `ToolOutput::Sheet` carries one [`SheetOutput`]. Its JSON is
//! `{ action, path, media: { sha256, bytes }, before_media?, step?, follows?, sheets, changed, more?, refused?, more_refused?, copied_from?, preview?, text, tells? }`:
//! `media.sha256` is the workbook version the call left, and the media store holds those bytes.
//! `before_media` is the version an edit started from, also in the media store. `step` counts
//! the calls of the same `code` run that left a version before this one did. `follows`, the step
//! of such an earlier call, is present only when the call compared the file with the version
//! that call left rather than with the one last seen. Each of
//! `changed` and `refused` is a list of at most [`MAX_LISTED_CELLS`] [`SheetCell`]s, and `more`
//! and `more_refused` count the rest: `{ sheet, cell, kind, input, value, error?, before? }`,
//! each text cut to [`MAX_CELL_CHARS`]. Every sheet name here, in `sheets` too, is cut as
//! [`shown_sheet`] cuts it. A changed cell's `before` is a [`CellBefore`],
//! `{ input, shown }`, absent when the cell was empty. `preview` is a
//! [`SheetPreview`], `{ sheet, range, rows }`: the top-left block of the sheet the call named,
//! or of the first sheet, as its cells show, which a card draws without loading the workbook. A
//! sheet with no cells has none. `tells`, present only when true, says `text` tells what the
//! other side changed.

#[cfg(test)]
use caudra_storage::media::MediaHash;
use caudra_storage::media::StoredMedia;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Book;
use super::address::{Rect, cell_a1, shown_sheet};
use super::diff::{CellChange, CellState, ChangeKind, Computed};

/// The most changed cells one output lists; `more` counts the rest.
pub const MAX_LISTED_CELLS: usize = 500;
/// The most rows and columns a [`SheetPreview`] holds.
pub const PREVIEW_ROWS: i32 = 20;
pub const PREVIEW_COLUMNS: i32 = 8;
/// The most characters of one cell a [`SheetPreview`] keeps.
pub const PREVIEW_CELL_CHARS: usize = 120;
/// The most characters of each text a [`SheetCell`] keeps: what is typed into the cell, the text
/// it computes to, and what it held before.
pub const MAX_CELL_CHARS: usize = 200;
const ELLIPSIS: char = '…';

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SheetAction {
    Create,
    Open,
    Write,
    Set,
    Format,
    Read,
}

impl SheetAction {
    pub const ALL: [Self; 6] = [
        Self::Create,
        Self::Open,
        Self::Write,
        Self::Set,
        Self::Format,
        Self::Read,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Open => "open",
            Self::Write => "write",
            Self::Set => "set",
            Self::Format => "format",
            Self::Read => "read",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    /// Whether the call changes the workbook file.
    pub fn writes(self) -> bool {
        !matches!(self, Self::Open | Self::Read)
    }
}

/// One cell a call changed, or refused to change because the other side changed it first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetCell {
    pub sheet: String,
    /// The cell's A1 address within its sheet, such as `B3`.
    pub cell: String,
    pub kind: ChangeKind,
    /// What is typed into the cell now: a formula starts with `=`. Empty once cleared.
    pub input: String,
    /// What the cell computes to now: `null`, a number, a string or a boolean.
    pub value: Value,
    /// The error code, such as `#DIV/0!`, when the cell computes to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What a changed cell held before the call, or none when it was empty. A refused cell has
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<CellBefore>,
}

/// A cell as it was before a call changed it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellBefore {
    /// What was typed into it: a formula starts with `=`.
    pub input: String,
    /// Its value as its format showed it.
    pub shown: String,
}

impl SheetCell {
    pub fn of(sheet: &str, change: &CellChange) -> Self {
        Self {
            before: change.before.as_ref().map(|state| CellBefore {
                input: marked(&state.input),
                shown: marked(&state.shown),
            }),
            ..Self::at(
                sheet,
                change.row,
                change.column,
                change.kind,
                change.after.as_ref(),
            )
        }
    }

    pub fn at(
        sheet: &str,
        row: i32,
        column: i32,
        kind: ChangeKind,
        state: Option<&CellState>,
    ) -> Self {
        let (input, value, error) = match state {
            None => (String::new(), Value::Null, None),
            Some(state) => match &state.value {
                Computed::Error(code) => (marked(&state.input), Value::Null, Some(code.clone())),
                Computed::Text(text) => (marked(&state.input), Value::String(marked(text)), None),
                value => (marked(&state.input), value.json(), None),
            },
        };
        Self {
            sheet: shown_sheet(sheet).into_owned(),
            cell: cell_a1(row, column),
            kind,
            input,
            value,
            error,
            before: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetOutput {
    pub action: SheetAction,
    /// The workbook's canonical path: the copy, when the call wrote one.
    pub path: String,
    /// The version the call left or read, stored in the media store.
    pub media: StoredMedia,
    /// The version an edit started from, stored in the media store: the original file for the
    /// first edit of a copy, and none for `create` or a call that only reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_media: Option<StoredMedia>,
    /// The call's place in the order the calls of its `code` run left their versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
    /// The step of the earlier call of the same `code` run whose version the call compared the
    /// file with, rather than the version last seen: `media` counts as seen only if that call
    /// counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<u64>,
    pub sheets: Vec<String>,
    /// Cells whose content, value or formatting the call changed, at most [`MAX_LISTED_CELLS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<SheetCell>,
    /// Changed cells beyond those listed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
    /// Cells the call left alone because the other side changed them since the version it
    /// started from, with what they hold now, at most [`MAX_LISTED_CELLS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<SheetCell>,
    /// Refused cells beyond those listed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more_refused: usize,
    /// The file the call was asked to change, when it wrote a copy because a save would drop
    /// features the file has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<SheetPreview>,
    /// What the model read.
    pub text: String,
    /// Whether `text` tells what the other side changed since the version last seen, or cells the
    /// call left as the other side changed them, which the model must read before the version
    /// counts as seen.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tells: bool,
}

/// The top-left block of one sheet's cells as the sheet shows them, at most [`PREVIEW_ROWS`] by
/// [`PREVIEW_COLUMNS`], each cut to [`PREVIEW_CELL_CHARS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetPreview {
    pub sheet: String,
    /// The block's cells within the sheet, such as `A1:H20`.
    pub range: String,
    /// The block's rows, each with one formatted value per column, empty for an empty cell.
    pub rows: Vec<Vec<String>>,
}

impl SheetPreview {
    /// The block of `sheet` from the top-left cell it uses, or `None` for a sheet with no cells.
    pub fn of(book: &Book, sheet: u32) -> Option<Self> {
        let used = book.used(sheet)?;
        let block = Rect {
            bottom: used.bottom.min(used.top + PREVIEW_ROWS - 1),
            right: used.right.min(used.left + PREVIEW_COLUMNS - 1),
            ..used
        };
        let rows = (block.top..=block.bottom)
            .map(|row| {
                (block.left..=block.right)
                    .map(|column| cut(book.shown(sheet, row, column)))
                    .collect()
            })
            .collect();
        Some(Self {
            sheet: shown_sheet(&book.sheet_name(sheet)).into_owned(),
            range: block.a1(),
            rows,
        })
    }
}

fn cut(text: String) -> String {
    match text.chars().nth(PREVIEW_CELL_CHARS) {
        None => text,
        Some(_) => text
            .chars()
            .take(PREVIEW_CELL_CHARS - 1)
            .chain([ELLIPSIS])
            .collect(),
    }
}

/// `text` cut to [`MAX_CELL_CHARS`], ending in a mark that says how long it was, so a cut text
/// never reads as the cell's own.
fn marked(text: &str) -> String {
    match text.char_indices().nth(MAX_CELL_CHARS) {
        None => text.to_owned(),
        Some((end, _)) => format!(
            "{}{ELLIPSIS} [cut from {} characters]",
            &text[..end],
            text.chars().count()
        ),
    }
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
impl SheetOutput {
    /// What a `sheet.write` that left the workbook at `path` holding `contents` answered, telling
    /// `told` of the other side's changes.
    pub fn left(path: &str, contents: &[u8], told: Option<&str>) -> Self {
        Self {
            action: SheetAction::Write,
            path: path.to_owned(),
            media: StoredMedia {
                sha256: MediaHash::of(contents),
                bytes: contents.len() as u64,
                width: None,
                height: None,
            },
            before_media: None,
            step: None,
            follows: None,
            sheets: Vec::new(),
            changed: Vec::new(),
            more: 0,
            refused: Vec::new(),
            more_refused: 0,
            copied_from: None,
            preview: None,
            text: told.unwrap_or_default().to_owned(),
            tells: told.is_some(),
        }
    }

    /// The same answer from a call that took `step` of its run.
    pub fn at(self, step: u64) -> Self {
        Self {
            step: Some(step),
            ..self
        }
    }

    /// The same answer from a call that compared the file with the version the call of its run
    /// that took `step` left.
    pub fn following(self, step: u64) -> Self {
        Self {
            follows: Some(step),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    const BEFORE_HASH: &str = "486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7";

    #[test_case(SheetAction::Write, true ; "write")]
    #[test_case(SheetAction::Read, false ; "read")]
    #[test_case(SheetAction::Open, false ; "open")]
    fn only_edits_write(action: SheetAction, writes: bool) {
        assert_eq!(action.writes(), writes);
        assert_eq!(SheetAction::parse(action.name()), Some(action));
    }

    #[test]
    fn an_output_keeps_its_wire_shape() {
        let wire = json!({
            "action": "set",
            "path": "/project/budget.xlsx",
            "media": {"sha256": HASH, "bytes": 5},
            "before_media": {"sha256": BEFORE_HASH, "bytes": 5},
            "step": 2,
            "follows": 1,
            "sheets": ["Q1"],
            "changed": [
                {"sheet": "Q1", "cell": "C2", "kind": "content", "input": "=1/0", "value": null, "error": "#DIV/0!", "before": {"input": "=B2*1.2", "shown": "1,440.00"}},
                {"sheet": "Q1", "cell": "C3", "kind": "content", "input": "7", "value": 7.0},
            ],
            "preview": {"sheet": "Q1", "range": "C2", "rows": [["#DIV/0!"]]},
            "text": "Set 1 cell",
        });
        let output: SheetOutput = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(output.changed[0].error.as_deref(), Some("#DIV/0!"));
        assert_eq!(output.changed[1].before, None);
        assert_eq!(serde_json::to_value(&output).unwrap(), wire);
    }

    #[test_case(PREVIEW_CELL_CHARS, PREVIEW_CELL_CHARS, false ; "a_cell_that_fits")]
    #[test_case(PREVIEW_CELL_CHARS + 1, PREVIEW_CELL_CHARS, true ; "a_longer_cell")]
    fn a_preview_cuts_long_cells(length: usize, kept: usize, cut_off: bool) {
        let shown = cut("é".repeat(length));
        assert_eq!(shown.chars().count(), kept);
        assert_eq!(shown.ends_with(ELLIPSIS), cut_off);
    }
}
