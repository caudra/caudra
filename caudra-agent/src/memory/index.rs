//! The topic index at the head of a project's memory view: rows of a topic,
//! what a later task that needs it looks like, and the notes that hold what
//! it needs. Dreams write it (`caudra_storage::memory_index`), the view shows
//! its current rows first, and recall reads them as a source of candidates.
//! A project whose view still keeps a line per entry gets no index: it would
//! repeat what the view already says.

use std::collections::BTreeSet;

use caudra_storage::memory_index::{IndexRow, StoredRow};

use super::search::{name_words, significant_words, stems};
use super::tree::{Part, Tree};
use crate::decisions::RERANK_BUDGET_CANDIDATES;

/// Most rows the index holds: what one engine budget judges, so recall can
/// offer the engine every row without waiting longer.
pub const MAX_ROWS: usize = RERANK_BUDGET_CANDIDATES;
/// Most bytes the index takes in the view.
pub const MAX_BYTES: usize = 4 * 1024;
/// The index takes at most one part in this many of a view's budget, so a
/// small view keeps room for its lines.
const BUDGET_SHARE: usize = 2;
/// Most notes one row names.
pub const MAX_ROW_NOTES: usize = 4;
pub const MAX_TOPIC_BYTES: usize = 60;
pub const MAX_CUE_BYTES: usize = 160;
/// How many sessions must have read a note before a new row may name it.
pub const MIN_READERS: u64 = 2;
/// What starts an index row in the view, where a summary line starts with its
/// address.
pub const ROW_PREFIX: &str = "index|";
/// Most rows whose notes join one recall's pool.
pub const MAX_RECALL_ROWS: usize = 3;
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

/// The current rows of an index, as a view of `budget` bytes shows them,
/// within [`MAX_ROWS`] and [`MAX_BYTES`] or the index's share of `budget`.
pub fn shown(rows: &[StoredRow], budget: usize) -> Vec<String> {
    let cap = MAX_BYTES.min(budget / BUDGET_SHARE);
    let mut used = 0;
    rows.iter()
        .filter(|stored| stored.current)
        .map(|stored| row_text(&stored.row))
        .take(MAX_ROWS)
        .take_while(|text| {
            used += row_size(text);
            used <= cap
        })
        .collect()
}

/// The rows of `rows` a recall offers the engine, at most `limit`: those
/// sharing the most of `words` in their topic, cue or note names first, then
/// the rest in order, each with how many words it shares.
pub fn by_words(rows: &[IndexRow], words: &BTreeSet<String>, limit: usize) -> Vec<(usize, usize)> {
    let words = stems(words);
    let mut shared: Vec<(usize, usize)> = rows
        .iter()
        .enumerate()
        .map(|(position, row)| {
            let mut held = significant_words(&row.topic);
            held.extend(significant_words(&row.cue));
            held.extend(row.names.iter().flat_map(|name| name_words(name)));
            (position, stems(&held).intersection(&words).count())
        })
        .collect();
    shared.sort_by(|(a, a_shared), (b, b_shared)| b_shared.cmp(a_shared).then(a.cmp(b)));
    shared.truncate(limit);
    shared
}

/// The rows of `ranked` that share a word, at most [`MAX_RECALL_ROWS`]: what
/// a recall takes from the index without the engine.
pub fn lexical(ranked: &[(usize, usize)]) -> Vec<usize> {
    ranked
        .iter()
        .filter(|(_, shared)| *shared > 0)
        .map(|(position, _)| *position)
        .take(MAX_RECALL_ROWS)
        .collect()
}

/// The notes `chosen` rows of `rows` name, each once, in row order.
pub fn names(rows: &[IndexRow], chosen: &[usize]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in chosen.iter().flat_map(|position| &rows[*position].names) {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::super::tree::VIEW;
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

    fn row(topic: &str, cue: &str, names: &[&str]) -> IndexRow {
        IndexRow {
            topic: topic.to_owned(),
            cue: cue.to_owned(),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn rows_sharing_more_words_come_first_and_only_sharing_rows_pass_alone() {
        let rows = [
            row(
                "storage",
                "add a column to the session table",
                &["schema.md"],
            ),
            row(TOPIC, CUE, &[RELEASE, CRATES]),
            row("publishing", "publish the crates", &[CRATES]),
        ];
        let words = significant_words("publish a release of the crates");

        let ranked = by_words(&rows, &words, rows.len());

        assert_eq!(ranked, [(1, 3), (2, 2), (0, 0)]);
        assert_eq!(lexical(&ranked), [1, 2]);
        assert_eq!(names(&rows, &lexical(&ranked)), [RELEASE, CRATES]);
    }

    #[test]
    fn a_row_names_its_topic_cue_and_notes() {
        assert_eq!(
            row_text(&stored(true, CUE).row),
            format!("{TOPIC}: {CUE} -> {RELEASE}, {CRATES}")
        );
    }

    #[test_case(VIEW, MAX_BYTES ; "the_full_view")]
    #[test_case(MAX_BYTES, MAX_BYTES / BUDGET_SHARE ; "a_small_view")]
    fn only_current_rows_show_within_the_caps(budget: usize, cap: usize) {
        let cue = "x".repeat(MAX_CUE_BYTES);
        let rows: Vec<StoredRow> = (0..MAX_ROWS * 2)
            .map(|index| stored(index % 2 == 0, &cue))
            .collect();

        let shown = shown(&rows, budget);

        let fit = cap / row_size(&row_text(&stored(true, &cue).row));
        assert_eq!(shown.len(), fit.min(MAX_ROWS));
    }
}
