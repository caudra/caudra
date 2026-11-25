//! The topic index dreams keep over a scope's notes: rows that name a task a
//! later session may take on and the notes it needs, each bound to the
//! versions it was written over. A row whose note changed, went or was
//! forgotten since stops being current, and stays out of the view and recall
//! until a dream writes the index again.
//!
//! The index is derived, so it lives in a table rather than among the notes:
//! the tree never summarizes it, writing it adds no journal entry, and no
//! `# Memory updated` reminder announces it.

use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;

use crate::memory_journal::{LIVE, MemoryJournal, MemoryJournalError};

const REPLACE_OPERATION: &str = "memory index replace";
const SOURCES_FIELD: &str = "index row notes";

/// Schema 64.
pub(crate) const TABLE: &str = r#"
CREATE TABLE memory_index (
    scope    TEXT NOT NULL,
    position INTEGER NOT NULL CHECK(position >= 0),
    topic    TEXT NOT NULL,
    cue      TEXT NOT NULL,
    sources  TEXT NOT NULL CHECK(json_valid(sources)),
    run_id   INTEGER,
    PRIMARY KEY(scope, position)
) STRICT, WITHOUT ROWID;
"#;

/// Drops the rows of scope `?1` that name note `?2`.
pub(crate) const FORGET_ROWS: &str = "DELETE FROM memory_index WHERE scope = ?1 AND EXISTS \
     (SELECT 1 FROM json_each(memory_index.sources) WHERE json_extract(value, '$.name') = ?2)";

/// One row: the topic, what a later task that needs it looks like, and the
/// notes, by name, that hold what it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRow {
    pub topic: String,
    pub cue: String,
    pub names: Vec<String>,
}

/// A stored row, and whether every note it names still holds the version it
/// was written over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRow {
    pub row: IndexRow,
    pub current: bool,
}

#[derive(Deserialize)]
struct Source {
    name: String,
}

impl MemoryJournal {
    /// Replaces the index of `scope` with `rows`, in order, each bound to the
    /// live version of every note it names. A row naming a note with no live
    /// version is left out. Returns how many rows were stored.
    pub fn replace_index(
        &self,
        scope: &str,
        rows: &[IndexRow],
        run_id: Option<i64>,
    ) -> Result<usize, MemoryJournalError> {
        let transaction = self.begin_write(REPLACE_OPERATION)?;
        transaction.execute("DELETE FROM memory_index WHERE scope = ?1", [scope])?;
        let live_seq =
            format!("SELECT seq FROM memory_entries WHERE scope = ?1 AND name = ?2 AND {LIVE}");
        let mut stored: i64 = 0;
        for row in rows {
            let mut sources = Vec::with_capacity(row.names.len());
            for name in &row.names {
                let seq: Option<i64> = transaction
                    .query_row(&live_seq, params![scope, name], |found| found.get(0))
                    .optional()?;
                let Some(seq) = seq else {
                    break;
                };
                sources.push(json!({"name": name, "seq": seq}));
            }
            if sources.is_empty() || sources.len() < row.names.len() {
                continue;
            }
            let sources = json!(sources).to_string();
            transaction.execute(
                "INSERT INTO memory_index (scope, position, topic, cue, sources, run_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![scope, stored, row.topic, row.cue, sources, run_id],
            )?;
            stored += 1;
        }
        transaction.commit()?;
        Ok(stored as usize)
    }

    /// Every row of the index of `scope`, in order.
    pub fn index(&self, scope: &str) -> Result<Vec<StoredRow>, MemoryJournalError> {
        let sql = format!(
            "SELECT topic, cue, sources, NOT EXISTS (SELECT 1 FROM \
             json_each(memory_index.sources) source WHERE NOT EXISTS (SELECT 1 FROM memory_entries \
             WHERE memory_entries.scope = ?1 \
             AND memory_entries.name = json_extract(source.value, '$.name') \
             AND memory_entries.seq = json_extract(source.value, '$.seq') AND {LIVE})) \
             FROM memory_index WHERE scope = ?1 ORDER BY position"
        );
        self.connection()
            .prepare(&sql)?
            .query_and_then([scope], |found| {
                let sources: String = found.get(2)?;
                let sources: Vec<Source> =
                    serde_json::from_str(&sources).map_err(|_| MemoryJournalError::Invalid {
                        field: SOURCES_FIELD,
                        value: sources.clone(),
                    })?;
                Ok(StoredRow {
                    row: IndexRow {
                        topic: found.get(0)?,
                        cue: found.get(1)?,
                        names: sources.into_iter().map(|source| source.name).collect(),
                    },
                    current: found.get(3)?,
                })
            })?
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::StateDir;
    use crate::memory_journal::{EntryOrigin, JournalChange};

    const SCOPE: &str = "projects/index";
    const OTHER_SCOPE: &str = "projects/other";
    const RELEASE: &str = "release.md";
    const CRATES: &str = "crates.md";
    const MISSING: &str = "missing.md";
    const TOPIC: &str = "release";
    const CUE: &str = "bump the version and publish";
    const RUN: i64 = 3;

    fn journal() -> (TempDir, MemoryJournal) {
        let state = TempDir::new().unwrap();
        let journal =
            MemoryJournal::open(&StateDir::from_path(state.path().to_path_buf())).unwrap();
        (state, journal)
    }

    fn write(journal: &MemoryJournal, name: &str, body: &str) {
        journal
            .append(
                SCOPE,
                JournalChange::Note {
                    name: name.to_owned(),
                    body: body.to_owned(),
                    created_ms: 0,
                    provenance: Default::default(),
                },
                &EntryOrigin::External,
                || Ok(()),
            )
            .unwrap();
    }

    fn row(names: &[&str]) -> IndexRow {
        IndexRow {
            topic: TOPIC.to_owned(),
            cue: CUE.to_owned(),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn a_row_holds_until_a_note_it_names_changes() {
        let (_state, journal) = journal();
        write(&journal, RELEASE, "tag");
        write(&journal, CRATES, "publish");
        journal
            .replace_index(SCOPE, &[row(&[RELEASE, CRATES]), row(&[CRATES])], Some(RUN))
            .unwrap();

        write(&journal, RELEASE, "tag after CI");

        let index = journal.index(SCOPE).unwrap();
        assert_eq!(
            index
                .iter()
                .map(|stored| stored.current)
                .collect::<Vec<_>>(),
            [false, true]
        );
        assert_eq!(index[0].row, row(&[RELEASE, CRATES]));
        assert!(journal.index(OTHER_SCOPE).unwrap().is_empty());
    }

    #[test]
    fn a_row_naming_a_note_that_is_not_live_is_left_out() {
        let (_state, journal) = journal();
        write(&journal, RELEASE, "tag");

        let stored = journal
            .replace_index(SCOPE, &[row(&[RELEASE, MISSING]), row(&[RELEASE])], None)
            .unwrap();

        assert_eq!(stored, 1);
        assert_eq!(journal.index(SCOPE).unwrap()[0].row, row(&[RELEASE]));
    }

    #[test]
    fn forgetting_a_note_drops_the_rows_that_name_it() {
        let (_state, journal) = journal();
        write(&journal, RELEASE, "tag");
        write(&journal, CRATES, "publish");
        journal
            .replace_index(SCOPE, &[row(&[RELEASE]), row(&[CRATES])], None)
            .unwrap();

        journal.forget(SCOPE, RELEASE, || Ok(())).unwrap();

        let index = journal.index(SCOPE).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].row, row(&[CRATES]));
    }
}
