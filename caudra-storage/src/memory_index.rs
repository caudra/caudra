//! The topic index dreams keep over a scope's notes: rows that name a task a
//! later session may take on and the notes it needs, each bound to the
//! versions it was written over. A row whose note changed, went or was
//! forgotten since stops being current, and stays out of the view and recall
//! until a dream writes the index again.
//!
//! The index is derived, so it lives in a table rather than among the notes:
//! the tree never summarizes it, writing it adds no journal entry, and no
//! `# Memory updated` reminder announces it.

use std::collections::HashMap;

use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;

use crate::memory_groups::run_live;
use crate::memory_journal::{EntryOrigin, LIVE, MemoryJournal, MemoryJournalError};

const REPLACE_OPERATION: &str = "memory index replace";
const DROP_RUN_OPERATION: &str = "memory index drop run";
const SOURCES_FIELD: &str = "index row notes";

/// Part of schema 62.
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

/// A dream run writing an index, which it may only while it runs under
/// `owner`'s lease at `now_ms` and no note of a scope it read was forgotten.
pub struct IndexWriter<'a> {
    pub run_id: i64,
    pub owner: &'a str,
    pub now_ms: i64,
}

/// What replacing an index stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    pub stored: usize,
    /// The topics of the rows left out because a note they name is not the
    /// version the writer read.
    pub moved: Vec<String>,
}

impl MemoryJournal {
    /// Replaces the index of `scope` with `rows`, in order, each bound to the
    /// live version of every note it names: the one `read` says the writer
    /// read, or one the writer's run wrote itself. A row naming a note whose
    /// live version is another, or none, is left out.
    /// `None`, and nothing changed, when `writer` no longer holds its run.
    pub fn replace_index(
        &self,
        scope: &str,
        rows: &[IndexRow],
        read: &HashMap<String, u64>,
        writer: Option<&IndexWriter<'_>>,
    ) -> Result<Option<Replaced>, MemoryJournalError> {
        let transaction = self.begin_write(REPLACE_OPERATION)?;
        if let Some(writer) = writer
            && !run_live(&transaction, writer.run_id, writer.owner, writer.now_ms)?
        {
            return Ok(None);
        }
        transaction.execute("DELETE FROM memory_index WHERE scope = ?1", [scope])?;
        let live_seq = format!(
            "SELECT seq, origin FROM memory_entries WHERE scope = ?1 AND name = ?2 AND {LIVE}"
        );
        let own = writer.map(|writer| EntryOrigin::Dream(writer.run_id).storage_name());
        let mut replaced = Replaced {
            stored: 0,
            moved: Vec::new(),
        };
        for row in rows {
            let mut sources = Vec::with_capacity(row.names.len());
            for name in &row.names {
                let live: Option<(i64, String)> = transaction
                    .query_row(&live_seq, params![scope, name], |found| {
                        Ok((found.get(0)?, found.get(1)?))
                    })
                    .optional()?;
                let Some((seq, origin)) = live else {
                    break;
                };
                let seen = u64::try_from(seq).ok() == read.get(name).copied();
                if !seen && own.as_ref() != Some(&origin) {
                    break;
                }
                sources.push(json!({"name": name, "seq": seq}));
            }
            if sources.is_empty() || sources.len() < row.names.len() {
                replaced.moved.push(row.topic.clone());
                continue;
            }
            transaction.execute(
                "INSERT INTO memory_index (scope, position, topic, cue, sources, run_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    scope,
                    i64::try_from(replaced.stored).unwrap_or(i64::MAX),
                    row.topic,
                    row.cue,
                    json!(sources).to_string(),
                    writer.map(|writer| writer.run_id)
                ],
            )?;
            replaced.stored += 1;
        }
        transaction.commit()?;
        Ok(Some(replaced))
    }

    /// Drops the rows of `scope` that run `run_id` wrote, as undoing the run
    /// does. Returns how many went.
    pub fn drop_run_index(&self, scope: &str, run_id: i64) -> Result<usize, MemoryJournalError> {
        self.write_one(
            DROP_RUN_OPERATION,
            "DELETE FROM memory_index WHERE scope = ?1 AND run_id = ?2",
            params![scope, run_id],
        )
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
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::learning::{DREAM, LearningStore};
    use crate::memory_journal::JournalChange;

    const SCOPE: &str = "projects/index";
    const OTHER_SCOPE: &str = "projects/other";
    const RELEASE: &str = "release.md";
    const CRATES: &str = "crates.md";
    const MISSING: &str = "missing.md";
    const TOPIC: &str = "release";
    const OTHER_TOPIC: &str = "crates";
    const CUE: &str = "bump the version and publish";
    const OWNER: &str = "dreamer";
    const NOW_MS: i64 = 1_000;
    const LEASE_MS: i64 = 60_000;

    fn journal() -> (TempDir, MemoryJournal) {
        let state = TempDir::new().unwrap();
        let journal =
            MemoryJournal::open(&StateDir::from_path(state.path().to_path_buf())).unwrap();
        (state, journal)
    }

    fn write(journal: &MemoryJournal, name: &str, body: &str) -> u64 {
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
            .unwrap()
            .unwrap()
    }

    fn row(topic: &str, names: &[&str]) -> IndexRow {
        IndexRow {
            topic: topic.to_owned(),
            cue: CUE.to_owned(),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    fn read(seqs: &[(&str, u64)]) -> HashMap<String, u64> {
        seqs.iter()
            .map(|(name, seq)| ((*name).to_owned(), *seq))
            .collect()
    }

    #[test]
    fn a_row_holds_until_a_note_it_names_changes() {
        let (_state, journal) = journal();
        let release = write(&journal, RELEASE, "tag");
        let crates = write(&journal, CRATES, "publish");
        let seen = read(&[(RELEASE, release), (CRATES, crates)]);
        journal
            .replace_index(
                SCOPE,
                &[row(TOPIC, &[RELEASE, CRATES]), row(OTHER_TOPIC, &[CRATES])],
                &seen,
                None,
            )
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
        assert_eq!(index[0].row, row(TOPIC, &[RELEASE, CRATES]));
        assert!(journal.index(OTHER_SCOPE).unwrap().is_empty());
    }

    /// A row is bound to the versions the dream read, never to whatever is
    /// live once it reports.
    #[test_case(&[RELEASE, MISSING] ; "a_note_that_is_not_live")]
    #[test_case(&[RELEASE, CRATES] ; "a_note_rewritten_after_the_dream_read_it")]
    fn a_row_naming_a_note_the_dream_did_not_read_as_it_is_is_left_out(names: &[&str]) {
        let (_state, journal) = journal();
        let release = write(&journal, RELEASE, "tag");
        let crates = write(&journal, CRATES, "publish");
        let seen = read(&[(RELEASE, release), (CRATES, crates)]);
        write(&journal, CRATES, "publish after tagging");

        let replaced = journal
            .replace_index(
                SCOPE,
                &[row(OTHER_TOPIC, names), row(TOPIC, &[RELEASE])],
                &seen,
                None,
            )
            .unwrap();

        assert_eq!(
            replaced,
            Some(Replaced {
                stored: 1,
                moved: vec![OTHER_TOPIC.to_owned()],
            })
        );
        assert_eq!(journal.index(SCOPE).unwrap()[0].row, row(TOPIC, &[RELEASE]));
    }

    #[test]
    fn forgetting_a_note_drops_the_rows_that_name_it() {
        let (_state, journal) = journal();
        let release = write(&journal, RELEASE, "tag");
        let crates = write(&journal, CRATES, "publish");
        let seen = read(&[(RELEASE, release), (CRATES, crates)]);
        journal
            .replace_index(
                SCOPE,
                &[row(TOPIC, &[RELEASE]), row(OTHER_TOPIC, &[CRATES])],
                &seen,
                None,
            )
            .unwrap();

        journal.forget(SCOPE, RELEASE, || Ok(())).unwrap();

        let index = journal.index(SCOPE).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].row, row(OTHER_TOPIC, &[CRATES]));
    }

    /// Forget may land while a dream runs: the index it reports then is
    /// refused whole, as are the rows of a run that lost its lease.
    #[test_case(true, OWNER => None ; "a_note_of_the_scope_was_forgotten")]
    #[test_case(false, "another-owner" => None ; "the_lease_is_another_owners")]
    #[test_case(false, OWNER => Some(1) ; "the_run_holds")]
    fn a_dream_writes_its_index_only_while_it_holds_its_run(
        forgotten: bool,
        owner: &str,
    ) -> Option<usize> {
        let (state, journal) = journal();
        let learning = LearningStore::open(&StateDir::from_path(state.path().into())).unwrap();
        let run = learning
            .begin(SCOPE, OWNER, NOW_MS, LEASE_MS, 0, DREAM, None)
            .unwrap()
            .unwrap();
        journal.enter_dream(run.id, &[SCOPE]).unwrap();
        let release = write(&journal, RELEASE, "tag");
        write(&journal, CRATES, "publish");
        if forgotten {
            journal.forget(SCOPE, CRATES, || Ok(())).unwrap();
        }
        let writer = IndexWriter {
            run_id: run.id,
            owner,
            now_ms: NOW_MS,
        };

        let replaced = journal
            .replace_index(
                SCOPE,
                &[row(TOPIC, &[RELEASE])],
                &read(&[(RELEASE, release)]),
                Some(&writer),
            )
            .unwrap();

        replaced.map(|replaced| replaced.stored)
    }

    #[test]
    fn undoing_a_run_drops_only_the_rows_it_wrote() {
        let (state, journal) = journal();
        let learning = LearningStore::open(&StateDir::from_path(state.path().into())).unwrap();
        let run = learning
            .begin(SCOPE, OWNER, NOW_MS, LEASE_MS, 0, DREAM, None)
            .unwrap()
            .unwrap();
        let release = write(&journal, RELEASE, "tag");
        let writer = IndexWriter {
            run_id: run.id,
            owner: OWNER,
            now_ms: NOW_MS,
        };
        journal
            .replace_index(
                SCOPE,
                &[row(TOPIC, &[RELEASE])],
                &read(&[(RELEASE, release)]),
                Some(&writer),
            )
            .unwrap();

        assert_eq!(journal.drop_run_index(SCOPE, run.id + 1).unwrap(), 0);
        assert_eq!(journal.drop_run_index(SCOPE, run.id).unwrap(), 1);
        assert!(journal.index(SCOPE).unwrap().is_empty());
    }
}
