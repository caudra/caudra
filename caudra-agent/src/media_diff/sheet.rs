//! Two versions of a workbook compared sheet by sheet and cell by cell, by the rules of the web's
//! visual diff (`caudra-serve/web/client/src/sheet/compare.ts`): sheets pair by name, then a
//! removed and an added sheet that share most of their rows as one renamed; columns, then rows,
//! align by what they hold; a cell changed when what was typed in it or the type and exact value
//! it holds changed, and one whose formatting alone changed is counted, not listed.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::align::{Pair, align_lines};
use crate::code::sheet::address::{Rect, cell_a1};

/// The most cells a sheet aligns by content, as the rows that hold anything times the columns
/// that do. A larger sheet compares cell by address.
pub const MAX_ALIGNED_CELLS: usize = 1_000_000;
/// How much of what two sheets, columns or rows hold they share at least to count as one changed.
const MOSTLY: f64 = 0.5;
/// The most values of a column that its likeness to another reads.
const MAX_SAMPLED: usize = 1_000;
const FORMULA: char = '=';
const FIELD: &str = "\u{0}";
/// What a run of empty lines aligns as, before how many there are.
const GAP: &str = "\u{1}";

/// The type of what a cell holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueType {
    Number,
    Text,
    Boolean,
    Error,
}

impl ValueType {
    fn name(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Text => "text",
            Self::Boolean => "boolean",
            Self::Error => "error",
        }
    }
}

/// A cell as a workbook holds it: what was typed, what it shows, the type of what it holds and
/// what it holds apart from its format, which for a number is its exact value as JavaScript
/// writes it, and its formatting as text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BookCell {
    pub input: String,
    pub shown: String,
    #[serde(rename = "type")]
    pub value_type: ValueType,
    pub value: String,
    pub style: String,
}

/// A sheet's cells that hold anything, by row, then column.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BookSheet {
    pub name: String,
    pub rows: BTreeMap<i32, BTreeMap<i32, BookCell>>,
}

/// A row or column of the aligned grid, by its number on each side, none on the side that lacks
/// it; or, with `count`, a run of that many empty ones from those numbers on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub old: Option<i32>,
    pub new: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CellKind {
    /// What was typed in it changed.
    Content,
    /// Only what it computes changed.
    Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CellChange {
    Added,
    Removed,
    Changed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellBefore {
    pub input: String,
    pub shown: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellAfter {
    pub input: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Values {
    pub before: String,
    pub after: String,
}

/// A cell that changed: where it is, how, and, for a formula whose value changed, both values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiffCell {
    pub cell: String,
    pub kind: CellKind,
    pub change: CellChange,
    pub recomputed: bool,
    pub before: CellBefore,
    pub after: CellAfter,
    pub values: Option<Values>,
}

/// The cells of a sheet whose formatting alone changed: how many, and the block around them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormatChange {
    pub count: usize,
    pub range: String,
}

/// One sheet compared: its name on each side, none where the sheet is missing; whether its lines
/// aligned by content or by address; the aligned rows and columns; the cells whose content or
/// value changed in grid order; and the cells whose formatting alone changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetDiff {
    pub old: Option<String>,
    pub new: Option<String>,
    pub aligned: bool,
    pub rows: Vec<Line>,
    pub columns: Vec<Line>,
    pub cells: Vec<DiffCell>,
    pub formats: Option<FormatChange>,
}

/// How many of `lines` a sheet in both workbooks gained and lost, every empty one in a run
/// counted.
pub fn inserted_and_deleted(lines: &[Line]) -> (usize, usize) {
    lines.iter().fold((0, 0), |(inserted, deleted), line| {
        let count = line.count.unwrap_or(1) as usize;
        match (line.old, line.new) {
            (None, _) => (inserted + count, deleted),
            (_, None) => (inserted, deleted + count),
            _ => (inserted, deleted),
        }
    })
}

/// The sheets of `old` and `new` paired by name, then a removed and an added sheet that share at
/// least half their rows as one renamed, and each pair compared. Sheets follow the new
/// workbook's order, removed ones last.
pub fn compare_books(old: &[BookSheet], new: &[BookSheet]) -> Vec<SheetDiff> {
    let old_by_name: HashMap<&str, &BookSheet> = old
        .iter()
        .map(|sheet| (sheet.name.as_str(), sheet))
        .collect();
    let new_names: HashSet<&str> = new.iter().map(|sheet| sheet.name.as_str()).collect();
    let mut unpaired: Vec<&BookSheet> = old
        .iter()
        .filter(|sheet| !new_names.contains(sheet.name.as_str()))
        .collect();
    let mut pairs: Vec<(Option<&BookSheet>, Option<&BookSheet>)> = Vec::new();
    for sheet in new {
        let before = match old_by_name.get(sheet.name.as_str()) {
            Some(same) => Some(*same),
            None => most_alike(sheet, &unpaired).map(|index| unpaired.remove(index)),
        };
        pairs.push((before, Some(sheet)));
    }
    pairs.extend(unpaired.into_iter().map(|sheet| (Some(sheet), None)));
    pairs
        .into_iter()
        .map(|(before, after)| compare_sheets(before, after))
        .collect()
}

fn most_alike(sheet: &BookSheet, candidates: &[&BookSheet]) -> Option<usize> {
    let rows: HashSet<String> = row_texts(sheet).collect();
    let mut best: Option<(usize, f64)> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        let texts: Vec<String> = row_texts(candidate).collect();
        let shared = texts.iter().filter(|text| rows.contains(*text)).count();
        let share = shared as f64 / texts.len().max(rows.len()).max(1) as f64;
        if share >= MOSTLY && share > best.map_or(0.0, |(_, share)| share) {
            best = Some((index, share));
        }
    }
    best.map(|(index, _)| index)
}

fn row_texts(sheet: &BookSheet) -> impl Iterator<Item = String> + '_ {
    sheet.rows.values().map(|cells| {
        cells
            .values()
            .map(|cell| cell.input.as_str())
            .collect::<Vec<_>>()
            .join(FIELD)
    })
}

/// The rows `sheet` fills, in order.
fn filled_rows(sheet: Option<&BookSheet>) -> Vec<i32> {
    sheet.map_or_else(Vec::new, |sheet| sheet.rows.keys().copied().collect())
}

/// The columns `sheet` fills, in order.
fn filled_columns(sheet: Option<&BookSheet>) -> Vec<i32> {
    let columns: BTreeSet<i32> = sheet
        .into_iter()
        .flat_map(|sheet| sheet.rows.values())
        .flat_map(|cells| cells.keys().copied())
        .collect();
    columns.into_iter().collect()
}

/// A line a sheet fills (`gap` 0), or the run of `gap` empty lines from `number` on.
#[derive(Clone, Copy)]
struct Run {
    number: i32,
    gap: i32,
}

/// `old` and `new` compared: columns aligned by what they hold, then rows by what they hold in
/// the columns both sides share, so neither an inserted row nor an inserted column marks every
/// cell after it changed. Columns that differ pair when they hold mostly the same values, rows
/// when most of their cells match.
pub fn compare_sheets(old: Option<&BookSheet>, new: Option<&BookSheet>) -> SheetDiff {
    let (old_rows, new_rows) = (filled_rows(old), filled_rows(new));
    let (old_columns, new_columns) = (filled_columns(old), filled_columns(new));
    let aligned = old_rows.len().max(new_rows.len()) * old_columns.len().max(new_columns.len())
        <= MAX_ALIGNED_CELLS;
    let (rows, columns) = match aligned {
        true => aligned_lines(old, new, &old_rows, &new_rows, &old_columns, &new_columns),
        false => (
            by_address(&old_rows, &new_rows, old.is_some(), new.is_some()),
            by_address(&old_columns, &new_columns, old.is_some(), new.is_some()),
        ),
    };
    let old_column_at: HashMap<i32, usize> = columns
        .iter()
        .enumerate()
        .filter_map(|(index, line)| Some((line.old?, index)))
        .collect();
    let new_column_at: HashMap<i32, usize> = columns
        .iter()
        .enumerate()
        .filter_map(|(index, line)| Some((line.new?, index)))
        .collect();
    let no_cells = BTreeMap::new();
    let mut cells = Vec::new();
    let mut formatted = 0;
    let mut rect: Option<Rect> = None;
    for row in &rows {
        let (old_cells, new_cells) = (
            row_cells_at(old, row.old).unwrap_or(&no_cells),
            row_cells_at(new, row.new).unwrap_or(&no_cells),
        );
        let filled: BTreeSet<usize> = old_cells
            .keys()
            .filter_map(|column| old_column_at.get(column))
            .chain(
                new_cells
                    .keys()
                    .filter_map(|column| new_column_at.get(column)),
            )
            .copied()
            .collect();
        for column_index in filled {
            let column = columns[column_index];
            let before = column.old.and_then(|number| old_cells.get(&number));
            let after = column.new.and_then(|number| new_cells.get(&number));
            let (at_row, at_column) = match (row.new, column.new) {
                (Some(row), Some(column)) => (row, column),
                _ => (row.old.unwrap_or_default(), column.old.unwrap_or_default()),
            };
            if let Some(changed) = cell_change(before, after, cell_a1(at_row, at_column)) {
                cells.push(changed);
            } else if before.map(|cell| &cell.style) != after.map(|cell| &cell.style)
                && input_of(before) == input_of(after)
                && same_value(before, after)
            {
                formatted += 1;
                let cell = Rect::cell(at_row, at_column);
                rect = Some(rect.map_or(cell, |rect| rect.union(cell)));
            }
        }
    }
    SheetDiff {
        old: old.map(|sheet| sheet.name.clone()),
        new: new.map(|sheet| sheet.name.clone()),
        aligned,
        rows,
        columns,
        cells,
        formats: rect.map(|rect| FormatChange {
            count: formatted,
            range: rect.a1(),
        }),
    }
}

fn aligned_lines(
    old: Option<&BookSheet>,
    new: Option<&BookSheet>,
    old_rows: &[i32],
    new_rows: &[i32],
    old_columns: &[i32],
    new_columns: &[i32],
) -> (Vec<Line>, Vec<Line>) {
    let (old_column_runs, new_column_runs) = (runs(old_columns), runs(new_columns));
    let (old_values, new_values) = (
        column_values(old, &old_column_runs),
        column_values(new, &new_column_runs),
    );
    let (old_sets, new_sets): (Vec<HashSet<&str>>, Vec<HashSet<&str>>) = (
        old_values.iter().map(|values| sampled(values)).collect(),
        new_values.iter().map(|values| sampled(values)).collect(),
    );
    let columns_alike = alike(&old_column_runs, &new_column_runs, |old, new| {
        mostly_shared(&old_sets[old], &new_sets[new])
    });
    let columns = lines(
        &align_lines(
            &texts(
                &old_column_runs,
                old_values.iter().map(|values| signature(values)),
            ),
            &texts(
                &new_column_runs,
                new_values.iter().map(|values| signature(values)),
            ),
            Some(&columns_alike),
        ),
        &old_column_runs,
        &new_column_runs,
    );
    let shared: Vec<&Line> = columns
        .iter()
        .filter(|line| line.old.is_some() && line.new.is_some() && line.count.is_none())
        .collect();
    let (old_row_runs, new_row_runs) = (runs(old_rows), runs(new_rows));
    let old_cells = row_cells(
        old,
        &old_row_runs,
        &shared
            .iter()
            .filter_map(|line| line.old)
            .collect::<Vec<_>>(),
    );
    let new_cells = row_cells(
        new,
        &new_row_runs,
        &shared
            .iter()
            .filter_map(|line| line.new)
            .collect::<Vec<_>>(),
    );
    let rows_alike = alike(&old_row_runs, &new_row_runs, |old, new| {
        mostly_match(&old_cells[old], &new_cells[new])
    });
    let rows = lines(
        &align_lines(
            &texts(
                &old_row_runs,
                old_cells.iter().map(|cells| cells.join(FIELD)),
            ),
            &texts(
                &new_row_runs,
                new_cells.iter().map(|cells| cells.join(FIELD)),
            ),
            Some(&rows_alike),
        ),
        &old_row_runs,
        &new_row_runs,
    );
    (rows, columns)
}

fn row_cells_at(
    sheet: Option<&BookSheet>,
    number: Option<i32>,
) -> Option<&BTreeMap<i32, BookCell>> {
    sheet?.rows.get(&number?)
}

fn shown_of(cell: Option<&BookCell>) -> &str {
    cell.map_or("", |cell| cell.shown.as_str())
}

fn input_of(cell: Option<&BookCell>) -> &str {
    cell.map_or("", |cell| cell.input.as_str())
}

fn value_of(cell: Option<&BookCell>) -> &str {
    cell.map_or("", |cell| cell.value.as_str())
}

/// Whether `before` and `after` hold the same value of the same type.
fn same_value(before: Option<&BookCell>, after: Option<&BookCell>) -> bool {
    before.map(|cell| cell.value_type) == after.map(|cell| cell.value_type)
        && value_of(before) == value_of(after)
}

/// How `before` became `after`, or none when it did not change. A value counts as changed by the
/// type and exact value of what the cell holds, not by what its format shows, so a new format
/// changes no value, and a result that moved past the digits shown, or text that took the place
/// of a logical value it reads as, does.
fn cell_change(
    before: Option<&BookCell>,
    after: Option<&BookCell>,
    cell: String,
) -> Option<DiffCell> {
    let (was_input, was_shown, was_value) = (input_of(before), shown_of(before), value_of(before));
    let (is_input, is_shown, is_value) = (input_of(after), shown_of(after), value_of(after));
    let retyped = was_input != is_input;
    let recomputed = !same_value(before, after);
    if !retyped && !recomputed {
        return None;
    }
    let formula = was_input.starts_with(FORMULA) || is_input.starts_with(FORMULA);
    let typed = |value: &str, cell: Option<&BookCell>| match cell {
        Some(cell) => format!("{value} ({})", cell.value_type.name()),
        None => value.to_owned(),
    };
    let (shown_before, shown_after) = match () {
        () if !recomputed || was_shown != is_shown => (was_shown.to_owned(), is_shown.to_owned()),
        () if was_value != is_value => (was_value.to_owned(), is_value.to_owned()),
        () => (typed(was_value, before), typed(is_value, after)),
    };
    let change = match () {
        () if was_input.is_empty() && was_value.is_empty() => CellChange::Added,
        () if is_input.is_empty() && is_value.is_empty() => CellChange::Removed,
        () => CellChange::Changed,
    };
    Some(DiffCell {
        cell,
        kind: match retyped {
            true => CellKind::Content,
            false => CellKind::Value,
        },
        change,
        recomputed,
        values: (formula && recomputed).then(|| Values {
            before: shown_before.clone(),
            after: shown_after.clone(),
        }),
        before: CellBefore {
            input: was_input.to_owned(),
            shown: shown_before,
        },
        after: CellAfter {
            input: is_input.to_owned(),
            value: shown_after,
        },
    })
}

/// `numbers`, the lines a sheet fills in order, each after the run of empty lines before it.
fn runs(numbers: &[i32]) -> Vec<Run> {
    let mut found = Vec::new();
    let mut next = 1;
    for &number in numbers {
        if number > next {
            found.push(Run {
                number: next,
                gap: number - next,
            });
        }
        found.push(Run { number, gap: 0 });
        next = number + 1;
    }
    found
}

/// What each of `runs` aligns by: a gap by how many empty lines it holds, a filled line by
/// `filled`.
fn texts(runs: &[Run], filled: impl Iterator<Item = String>) -> Vec<String> {
    runs.iter()
        .zip(filled)
        .map(|(run, filled)| match run.gap {
            0 => filled,
            gap => format!("{GAP}{gap}"),
        })
        .collect()
}

/// Whether the runs at two indexes pair as one changed: two gaps always, a gap and a filled line
/// never, and two filled lines when `filled` says so.
fn alike<'a>(
    old: &'a [Run],
    new: &'a [Run],
    filled: impl Fn(usize, usize) -> bool + 'a,
) -> impl Fn(usize, usize) -> bool + 'a {
    move |old_index, new_index| match (old[old_index].gap, new[new_index].gap) {
        (0, 0) => filled(old_index, new_index),
        (old_gap, new_gap) => old_gap != 0 && new_gap != 0,
    }
}

/// What each of `runs`, the columns `sheet` fills and the gaps between them, types, top to
/// bottom, by row: nothing for a gap.
fn column_values<'a>(sheet: Option<&'a BookSheet>, runs: &[Run]) -> Vec<Vec<(i32, &'a str)>> {
    let at: HashMap<i32, usize> = runs
        .iter()
        .enumerate()
        .filter(|(_, run)| run.gap == 0)
        .map(|(index, run)| (run.number, index))
        .collect();
    let mut columns = vec![Vec::new(); runs.len()];
    for (row, cells) in sheet.into_iter().flat_map(|sheet| &sheet.rows) {
        for (column, cell) in cells {
            if let Some(&index) = at.get(column) {
                columns[index].push((*row, cell.input.as_str()));
            }
        }
    }
    columns
}

fn signature(values: &[(i32, &str)]) -> String {
    values
        .iter()
        .map(|(row, input)| format!("{row}{FIELD}{input}"))
        .collect::<Vec<_>>()
        .join(FIELD)
}

fn sampled<'a>(values: &[(i32, &'a str)]) -> HashSet<&'a str> {
    values
        .iter()
        .take(MAX_SAMPLED)
        .map(|(_, input)| *input)
        .collect()
}

/// Whether most of the values either column holds, as sampled, both hold.
fn mostly_shared(old: &HashSet<&str>, new: &HashSet<&str>) -> bool {
    let both = old.intersection(new).count();
    both as f64 / (old.len() + new.len() - both).max(1) as f64 >= MOSTLY
}

/// What each of `runs`, the rows `sheet` fills and the gaps between them, types in `columns`, in
/// order: nothing for a gap.
fn row_cells(sheet: Option<&BookSheet>, runs: &[Run], columns: &[i32]) -> Vec<Vec<String>> {
    runs.iter()
        .map(|run| {
            let cells = match run.gap {
                0 => sheet.and_then(|sheet| sheet.rows.get(&run.number)),
                _ => None,
            };
            cells.map_or_else(Vec::new, |cells| {
                columns
                    .iter()
                    .map(|column| input_of(cells.get(column)).to_owned())
                    .collect()
            })
        })
        .collect()
}

/// Whether most of the cells either row fills match.
fn mostly_match(old: &[String], new: &[String]) -> bool {
    let (mut filled, mut same) = (0, 0);
    for (index, input) in old.iter().enumerate() {
        let other = new.get(index).map_or("", String::as_str);
        if input.is_empty() && other.is_empty() {
            continue;
        }
        filled += 1;
        if input == other {
            same += 1;
        }
    }
    filled > 0 && same as f64 / filled as f64 >= MOSTLY
}

/// Aligned indexes into `old_runs` and `new_runs` as the lines they stand for. Two gaps paired
/// share as many empty lines as both hold, and the rest of the longer one stands deleted or
/// inserted.
fn lines(pairs: &[Pair], old_runs: &[Run], new_runs: &[Run]) -> Vec<Line> {
    let alone = |run: &Run, old: bool| Line {
        old: old.then_some(run.number),
        new: (!old).then_some(run.number),
        count: (run.gap != 0).then_some(run.gap),
    };
    let mut found = Vec::new();
    for pair in pairs {
        let before = pair.old.map(|index| &old_runs[index]);
        let after = pair.new.map(|index| &new_runs[index]);
        match (before, after) {
            (None, Some(after)) => found.push(alone(after, false)),
            (Some(before), None) => found.push(alone(before, true)),
            (Some(before), Some(after)) if before.gap == 0 && after.gap == 0 => found.push(Line {
                old: Some(before.number),
                new: Some(after.number),
                count: None,
            }),
            (Some(before), Some(after)) if before.gap == 0 || after.gap == 0 => {
                found.push(alone(before, true));
                found.push(alone(after, false));
            }
            (Some(before), Some(after)) => {
                let both = before.gap.min(after.gap);
                found.push(Line {
                    old: Some(before.number),
                    new: Some(after.number),
                    count: Some(both),
                });
                if before.gap > both {
                    found.push(Line {
                        old: Some(before.number + both),
                        new: None,
                        count: Some(before.gap - both),
                    });
                }
                if after.gap > both {
                    found.push(Line {
                        old: None,
                        new: Some(after.number + both),
                        count: Some(after.gap - both),
                    });
                }
            }
            (None, None) => {}
        }
    }
    found
}

/// Each line any side holds, once, in order, the same number on every side the sheet is on.
fn by_address(old: &[i32], new: &[i32], has_old: bool, has_new: bool) -> Vec<Line> {
    let numbers: BTreeSet<i32> = old.iter().chain(new).copied().collect();
    numbers
        .into_iter()
        .map(|number| Line {
            old: has_old.then_some(number),
            new: has_new.then_some(number),
            count: None,
        })
        .collect()
}
