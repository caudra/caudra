//! The project's topic index as a dream sees and rewrites it: the rows it
//! holds, the notes a new row may name, and the host's checks on the `index`
//! operation that replaces it. A new row names only notes read in at least
//! [`MIN_READERS`] sessions or named by a row that still holds, so the index
//! follows what sessions use and the dream judges what it is for.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

use caudra_config::LearningTarget;
use caudra_storage::memory_index::{IndexRow, StoredRow};
use serde::Deserialize;
use serde_json::Value;

use super::Place;
use super::report::{DreamReport, MALFORMED, OVER_CAP};
use super::worklist::Note;
use crate::learning::apply::{Dropped, SECRET};
use crate::memory::index::{
    MAX_BYTES, MAX_CUE_BYTES, MAX_ROW_NOTES, MAX_ROWS, MAX_TOPIC_BYTES, MIN_READERS, folds,
    row_size, row_text,
};
use crate::memory::store::{MemoryError, MemoryStore};
use crate::memory::tree::VIEW;
use crate::permissions::review::redact_text;

const SECTION: &str = include_str!("../../prompts/dream_index.md");
/// Notes the section lists as ready for a row, most read first.
const MAX_LISTED: usize = 60;
/// Notes ready for a row that make a dream worth running for an index the
/// project does not have yet.
const MIN_READY: usize = 3;
const OP: &str = "index";
const OP_FIELD: &str = "op";
const STALE_MARK: &str = " (stale: a note it names changed since)";
pub const NO_INDEX: &str = "the project keeps a line per note, so it gets no index";
pub const SECOND_INDEX: &str = "a run writes the index once";
pub const BAD_ROW: &str = "a row needs a one-line topic and cue within their caps";
pub const BAD_NOTES: &str = "a row names 1 to 4 live project notes";
pub const UNREAD: &str = "names a note fewer than two sessions read";

/// The index a dream may rewrite, when the project's view folds.
#[derive(Debug, Clone, Default)]
pub struct IndexGround {
    pub rows: Vec<StoredRow>,
    /// Each live project note's heading and how many sessions read it.
    pub notes: BTreeMap<String, (String, u64)>,
}

#[derive(Deserialize)]
struct RawIndex {
    #[serde(default)]
    rows: Vec<RawRow>,
}

#[derive(Deserialize)]
struct RawRow {
    topic: String,
    cue: String,
    notes: Vec<String>,
}

impl IndexGround {
    /// `None` when the project's view still keeps a line per entry.
    pub fn new(store: &MemoryStore, notes: &[Note]) -> Result<Option<Self>, MemoryError> {
        let tree = store.load()?.tree;
        if !folds(&tree, &tree.fold(VIEW), VIEW) {
            return Ok(None);
        }
        let rows = store.journal().index(store.scope())?;
        let notes = notes
            .iter()
            .filter(|note| note.place == Place::Project)
            .map(|note| {
                let meta = &note.entry.meta;
                (meta.name.clone(), (meta.heading.clone(), note.access.read))
            })
            .collect();
        Ok(Some(Self { rows, notes }))
    }

    /// Whether the index alone is worth a dream: a row went stale, or there
    /// is none yet and enough notes are ready for one.
    pub fn due(&self) -> bool {
        self.rows.iter().any(|stored| !stored.current)
            || (self.rows.is_empty() && self.ready().count() >= MIN_READY)
    }

    /// Notes a row may name: read in enough sessions, or named by a row that
    /// still holds.
    fn ready(&self) -> impl Iterator<Item = (&String, &(String, u64))> {
        let kept: HashSet<&String> = self
            .rows
            .iter()
            .filter(|stored| stored.current)
            .flat_map(|stored| &stored.row.names)
            .collect();
        self.notes
            .iter()
            .filter(move |(name, (_, readers))| *readers >= MIN_READERS || kept.contains(name))
    }

    /// The prompt's index section: what the index is for, its rows, and the
    /// notes a row may name.
    pub fn section(&self) -> String {
        let mut section = format!("\n{SECTION}\n### Rows now\n\n");
        if self.rows.is_empty() {
            section.push_str("None yet.\n");
        }
        for stored in &self.rows {
            let mark = if stored.current { "" } else { STALE_MARK };
            let _ = writeln!(section, "- {}{mark}", redact_text(&row_text(&stored.row)));
        }
        section.push_str("\n### Notes a row may name\n\n");
        let mut ready: Vec<_> = self.ready().collect();
        ready.sort_by(|(a, (_, a_read)), (b, (_, b_read))| b_read.cmp(a_read).then(a.cmp(b)));
        for (name, (heading, readers)) in ready.into_iter().take(MAX_LISTED) {
            let _ = writeln!(
                section,
                "- `{name}`, read in {readers} sessions: {}",
                redact_text(heading)
            );
        }
        section
    }
}

/// Checks the report's `index` operation against `ground`: the rows that
/// pass, at most [`MAX_ROWS`] and [`MAX_BYTES`], and what was dropped. Each
/// failing row is dropped alone. `None` when the report wrote no index.
pub fn validate(
    report: &DreamReport,
    ground: Option<&IndexGround>,
) -> (Option<Vec<IndexRow>>, Vec<Dropped>) {
    let mut dropped = Vec::new();
    let mut accepted: Option<Vec<IndexRow>> = None;
    for raw in report.ops.iter().filter(|op| is_index(op)) {
        let Some(ground) = ground else {
            dropped.push(drop_reason(OP, NO_INDEX));
            continue;
        };
        if accepted.is_some() {
            dropped.push(drop_reason(OP, SECOND_INDEX));
            continue;
        }
        let Ok(index) = serde_json::from_value::<RawIndex>(raw.clone()) else {
            dropped.push(drop_reason(OP, MALFORMED));
            continue;
        };
        let ready: HashSet<&String> = ground.ready().map(|(name, _)| name).collect();
        let mut rows = Vec::new();
        let mut used = 0;
        for raw_row in index.rows {
            let row = match checked(raw_row, ground, &ready) {
                Ok(row) => row,
                Err((topic, reason)) => {
                    dropped.push(drop_reason(&topic, reason));
                    continue;
                }
            };
            let size = row_size(&row_text(&row));
            if rows.len() == MAX_ROWS || used + size > MAX_BYTES {
                dropped.push(drop_reason(&row.topic, OVER_CAP));
                continue;
            }
            used += size;
            rows.push(row);
        }
        accepted = Some(rows);
    }
    (accepted, dropped)
}

/// Whether `op` is an `index` operation, which [`super::report::validate`]
/// leaves to [`validate`].
pub fn is_index(op: &Value) -> bool {
    op.get(OP_FIELD).and_then(Value::as_str) == Some(OP)
}

fn checked(
    raw: RawRow,
    ground: &IndexGround,
    ready: &HashSet<&String>,
) -> Result<IndexRow, (String, &'static str)> {
    let topic = raw.topic.trim().to_owned();
    let cue = raw.cue.trim().to_owned();
    let refuse = |reason| Err((topic.clone(), reason));
    let line = |text: &str, cap: usize| {
        !text.is_empty() && text.len() <= cap && !text.contains(['\n', '\r'])
    };
    if !line(&topic, MAX_TOPIC_BYTES) || !line(&cue, MAX_CUE_BYTES) {
        return refuse(BAD_ROW);
    }
    if redact_text(&topic) != topic || redact_text(&cue) != cue {
        return refuse(SECRET);
    }
    let mut names: Vec<String> = Vec::new();
    for name in raw.notes {
        let name = name.trim().to_owned();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty()
        || names.len() > MAX_ROW_NOTES
        || names.iter().any(|name| !ground.notes.contains_key(name))
    {
        return refuse(BAD_NOTES);
    }
    if names.iter().any(|name| !ready.contains(name)) {
        return refuse(UNREAD);
    }
    Ok(IndexRow { topic, cue, names })
}

fn drop_reason(item: &str, reason: &str) -> Dropped {
    Dropped {
        target: LearningTarget::Memory.as_str().to_owned(),
        item: item.to_owned(),
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const RELEASE: &str = "release.md";
    const CRATES: &str = "crates.md";
    const QUIET: &str = "quiet.md";
    const MISSING: &str = "missing.md";
    const TOPIC: &str = "release";
    const CUE: &str = "bump the version and publish the crate";

    fn ground(rows: Vec<StoredRow>) -> IndexGround {
        IndexGround {
            rows,
            notes: BTreeMap::from([
                (RELEASE.to_owned(), ("Release".to_owned(), 3)),
                (CRATES.to_owned(), ("Crates".to_owned(), 2)),
                (QUIET.to_owned(), ("Quiet".to_owned(), 0)),
            ]),
        }
    }

    fn report(ops: Vec<Value>) -> DreamReport {
        DreamReport {
            ops,
            ..DreamReport::default()
        }
    }

    fn index_op(rows: Value) -> Value {
        json!({"op": "index", "rows": rows})
    }

    fn row(topic: &str, notes: &[&str]) -> Value {
        json!({"topic": topic, "cue": CUE, "notes": notes})
    }

    fn reasons(dropped: &[Dropped]) -> Vec<&str> {
        dropped
            .iter()
            .map(|dropped| dropped.reason.as_str())
            .collect()
    }

    #[test]
    fn rows_over_notes_sessions_read_are_kept() {
        let (rows, dropped) = validate(
            &report(vec![index_op(json!([row(TOPIC, &[RELEASE, CRATES])]))]),
            Some(&ground(Vec::new())),
        );

        assert_eq!(
            rows,
            Some(vec![IndexRow {
                topic: TOPIC.to_owned(),
                cue: CUE.to_owned(),
                names: vec![RELEASE.to_owned(), CRATES.to_owned()],
            }])
        );
        assert!(dropped.is_empty());
    }

    #[test_case(row(TOPIC, &[QUIET]), UNREAD ; "a_note_no_session_read")]
    #[test_case(row(TOPIC, &[MISSING]), BAD_NOTES ; "a_note_that_does_not_exist")]
    #[test_case(row(TOPIC, &[]), BAD_NOTES ; "no_note")]
    #[test_case(row(TOPIC, &[RELEASE, CRATES, QUIET, MISSING, "fifth.md"]), BAD_NOTES ; "too_many_notes")]
    #[test_case(row("two\nlines", &[RELEASE]), BAD_ROW ; "a_topic_over_two_lines")]
    #[test_case(row(&"t".repeat(MAX_TOPIC_BYTES + 1), &[RELEASE]), BAD_ROW ; "a_topic_over_its_cap")]
    fn a_failing_row_is_dropped_alone(failing: Value, reason: &str) {
        let (rows, dropped) = validate(
            &report(vec![index_op(json!([failing, row(TOPIC, &[RELEASE])]))]),
            Some(&ground(Vec::new())),
        );

        assert_eq!(rows.map(|rows| rows.len()), Some(1));
        assert_eq!(reasons(&dropped), [reason]);
    }

    #[test]
    fn a_note_a_current_row_names_may_stay_unread() {
        let kept = StoredRow {
            row: IndexRow {
                topic: TOPIC.to_owned(),
                cue: CUE.to_owned(),
                names: vec![QUIET.to_owned()],
            },
            current: true,
        };

        let (rows, _) = validate(
            &report(vec![index_op(json!([row(TOPIC, &[QUIET])]))]),
            Some(&ground(vec![kept])),
        );

        assert_eq!(rows.map(|rows| rows.len()), Some(1));
    }

    #[test]
    fn rows_past_the_caps_are_dropped() {
        let many: Vec<Value> = (0..MAX_ROWS + 2)
            .map(|index| row(&format!("{TOPIC}-{index}"), &[RELEASE]))
            .collect();

        let (rows, dropped) = validate(
            &report(vec![index_op(Value::Array(many))]),
            Some(&ground(Vec::new())),
        );

        assert_eq!(rows.map(|rows| rows.len()), Some(MAX_ROWS));
        assert_eq!(reasons(&dropped), [OVER_CAP, OVER_CAP]);
    }

    #[test_case(None, &[NO_INDEX] ; "a_project_without_an_index")]
    #[test_case(Some(ground(Vec::new())), &[SECOND_INDEX] ; "a_second_index")]
    fn an_index_the_run_may_not_write_is_dropped(ground: Option<IndexGround>, expected: &[&str]) {
        let op = index_op(json!([row(TOPIC, &[RELEASE])]));

        let (_, dropped) = validate(&report(vec![op.clone(), op]), ground.as_ref());

        assert_eq!(
            reasons(&dropped)[reasons(&dropped).len() - expected.len()..],
            *expected
        );
    }

    #[test]
    fn an_index_is_due_once_a_row_goes_stale_or_enough_notes_are_ready() {
        let stale = StoredRow {
            row: IndexRow {
                topic: TOPIC.to_owned(),
                cue: CUE.to_owned(),
                names: vec![RELEASE.to_owned()],
            },
            current: false,
        };
        let mut ready = ground(Vec::new());
        ready
            .notes
            .insert(MISSING.to_owned(), (TOPIC.to_owned(), MIN_READERS));

        assert!(ground(vec![stale]).due());
        assert!(!ground(Vec::new()).due());
        assert!(ready.due());
    }
}
