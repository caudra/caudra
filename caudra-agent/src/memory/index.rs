//! The topic index at the head of a project's memory view: rows of a topic,
//! what a later task that needs it looks like, and the notes that hold what
//! it needs. Dreams write it (`caudra_storage::memory_index`), the view shows
//! its current rows first, and recall reads them as a source of candidates.
//! A project whose view still keeps a line per entry gets no index: it would
//! repeat what the view already says.

use caudra_storage::memory_index::{IndexRow, StoredRow};

use super::tree::{Part, Tree};

/// Most rows the index holds.
pub const MAX_ROWS: usize = 40;
/// Most bytes the index takes in the view.
pub const MAX_BYTES: usize = 4 * 1024;
/// Most notes one row names.
pub const MAX_ROW_NOTES: usize = 4;
pub const MAX_TOPIC_BYTES: usize = 60;
pub const MAX_CUE_BYTES: usize = 160;
/// How many sessions must have read a note before a new row may name it.
pub const MIN_READERS: u64 = 2;
/// What starts an index row in the view, where a summary line starts with its
/// address.
pub const ROW_PREFIX: &str = "index|";
const TOPIC_SEPARATOR: &str = ": ";
const NOTES_SEPARATOR: &str = " -> ";
const NAME_SEPARATOR: &str = ", ";

/// A row as the view shows it: `topic: cue -> a.md, b.md`.
pub fn row_text(row: &IndexRow) -> String {
    format!(
        "{}{TOPIC_SEPARATOR}{}{NOTES_SEPARATOR}{}",
        row.topic,
        row.cue,
        row.names.join(NAME_SEPARATOR)
    )
}

/// Bytes a row takes in the view.
pub fn row_size(text: &str) -> usize {
    ROW_PREFIX.len() + text.len() + 1
}

/// Whether the view of `parts` at `budget` no longer keeps a line per entry,
/// which is when a project is big enough for an index.
pub fn folds(tree: &Tree, parts: &[Part], budget: usize) -> bool {
    parts.iter().any(|part| part.level > 0) || tree.size(parts) > budget
}

/// The current rows of an index, as the view shows them, within
/// [`MAX_ROWS`] and [`MAX_BYTES`].
pub fn shown(rows: &[StoredRow]) -> Vec<String> {
    let mut used = 0;
    rows.iter()
        .filter(|stored| stored.current)
        .map(|stored| row_text(&stored.row))
        .take(MAX_ROWS)
        .take_while(|text| {
            used += row_size(text);
            used <= MAX_BYTES
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPIC: &str = "release";
    const CUE: &str = "bump the version and publish the crate";
    const RELEASE: &str = "release.md";
    const CRATES: &str = "crates.md";

    fn stored(current: bool, cue: &str) -> StoredRow {
        StoredRow {
            row: IndexRow {
                topic: TOPIC.to_owned(),
                cue: cue.to_owned(),
                names: vec![RELEASE.to_owned(), CRATES.to_owned()],
            },
            current,
        }
    }

    #[test]
    fn a_row_names_its_topic_cue_and_notes() {
        assert_eq!(
            row_text(&stored(true, CUE).row),
            format!("{TOPIC}: {CUE} -> {RELEASE}, {CRATES}")
        );
    }

    #[test]
    fn only_current_rows_show_within_the_caps() {
        let cue = "x".repeat(MAX_CUE_BYTES);
        let rows: Vec<StoredRow> = (0..MAX_ROWS * 2)
            .map(|index| stored(index % 2 == 0, &cue))
            .collect();

        let shown = shown(&rows);

        let size: usize = shown.iter().map(|text| row_size(text)).sum();
        assert!(size <= MAX_BYTES);
        assert!(shown.len() < MAX_ROWS);
        assert_eq!(
            shown.len(),
            MAX_BYTES / row_size(&row_text(&stored(true, &cue).row))
        );
    }
}
