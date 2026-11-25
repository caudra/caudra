//! What a `sheet` call reports: the structured output a card, the web's live view and a session
//! replay read, kept serde-stable because sessions store it.
//!
//! `ToolOutput::Sheet` carries one [`SheetOutput`]. Its JSON is
//! `{ action, path, media: { sha256, bytes }, sheets, changed, refused?, more?, copied_from?, text }`:
//! `media.sha256` is the workbook version the call left, and the media store holds those bytes.
//! Each of `changed` and `refused` is a list of [`SheetCell`]:
//! `{ sheet, cell, kind, input, value, error? }`.

use caudra_storage::media::StoredMedia;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::address::cell_a1;
use super::diff::{CellChange, CellState, ChangeKind, Computed};

/// The most changed cells one output lists; `more` counts the rest.
pub const MAX_LISTED_CELLS: usize = 500;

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
}

impl SheetCell {
    pub fn of(sheet: &str, change: &CellChange) -> Self {
        Self::at(
            sheet,
            change.row,
            change.column,
            change.kind,
            change.after.as_ref(),
        )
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
                Computed::Error(code) => (state.input.clone(), Value::Null, Some(code.clone())),
                value => (state.input.clone(), value.json(), None),
            },
        };
        Self {
            sheet: sheet.to_owned(),
            cell: cell_a1(row, column),
            kind,
            input,
            value,
            error,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetOutput {
    pub action: SheetAction,
    /// The workbook's absolute path: the copy, when the call wrote one.
    pub path: String,
    /// The version the call left or read, stored in the media store.
    pub media: StoredMedia,
    pub sheets: Vec<String>,
    /// Cells whose content, value or formatting the call changed, at most [`MAX_LISTED_CELLS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<SheetCell>,
    /// Changed cells beyond those listed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
    /// Cells the call left alone because the other side changed them since the version it
    /// started from, with what they hold now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<SheetCell>,
    /// The file the call was asked to change, when it wrote a copy because a save would drop
    /// features the file has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<String>,
    /// What the model read.
    pub text: String,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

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
            "sheets": ["Q1"],
            "changed": [{"sheet": "Q1", "cell": "C2", "kind": "content", "input": "=1/0", "value": null, "error": "#DIV/0!"}],
            "text": "Set 1 cell",
        });
        let output: SheetOutput = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(output.changed[0].error.as_deref(), Some("#DIV/0!"));
        assert_eq!(serde_json::to_value(&output).unwrap(), wire);
    }
}
