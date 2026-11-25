//! Dreaming: a learning run that rereads a few notes beside the history that
//! bears on them, and revises, merges, retires, confirms or gives cue words
//! to them. Each operation applies whole through the memory journal as the
//! run's, and reverts whole.

pub mod anchors;
pub mod prompt;
pub mod report;
pub mod worklist;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use caudra_config::{LearningTarget, MemoryConfig};
use caudra_storage::StateDir;
use caudra_storage::learning::{LearningStore, StoredEdit};
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_groups::{BodyChange, ChangeGroup, Expected, Holds, Ledger, NoteChange};
use caudra_storage::memory_journal::{EntryOrigin, Provenance, body_hash};
use caudra_storage::sessions::SessionError;
use thiserror::Error;
use tracing::warn;

use self::report::{CUES_TARGET, DreamPlan, OpKind, PlannedOp};
use super::apply::{GLOBAL_PATH_SEPARATOR, Reverted, RunCounts, global_note};
use crate::memory::global;
use crate::memory::store::{MemoryError, MemoryStore, journal_body, now_ms};

pub const MARKDOWN_SUFFIX: &str = ".md";

#[derive(Debug, Error)]
pub enum DreamError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("dream run {run_id} operation {op} changed notes in more than one place")]
    MixedPlaces { run_id: i64, op: i64 },
}

/// Where a note lives: the project's memory, or a collection on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Place {
    Project,
    Collection(Collection),
}

impl Place {
    /// The place and note name a learned edit's path names.
    pub fn locate(address: &str) -> (Self, &str) {
        match global_note(address) {
            Some((collection, name)) => (Self::Collection(collection), name),
            None => (Self::Project, address),
        }
    }

    /// The path a learned edit of note `name` here records.
    pub fn address(&self, name: &str) -> String {
        match self {
            Self::Project => name.to_owned(),
            Self::Collection(collection) => {
                format!("{}{GLOBAL_PATH_SEPARATOR}{name}", collection.scope())
            }
        }
    }

    /// The memory this place names, a collection kept in `global_dir` when set.
    pub fn store(
        &self,
        state: &StateDir,
        cwd: &Path,
        global_dir: Option<&Path>,
    ) -> Result<Arc<MemoryStore>, MemoryError> {
        match self {
            Self::Project => MemoryStore::for_cwd(state, cwd),
            Self::Collection(collection) => MemoryStore::global(state, collection, global_dir),
        }
    }

    /// The note name `address` holds when it names a note here.
    pub fn name_in<'a>(&self, address: &'a str) -> Option<&'a str> {
        let (place, name) = Self::locate(address);
        (place == *self).then_some(name)
    }
}

/// A note as the dream was shown it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownNote {
    pub name: String,
    pub body: String,
    pub hash: [u8; 32],
    pub place: Place,
    pub cues: Vec<String>,
    /// A cheap check of what it names failed, which backs a change on its own.
    pub failed_check: bool,
}

impl ShownNote {
    pub fn new(place: Place, name: String, body: String, cues: Vec<String>) -> Self {
        Self {
            hash: body_hash(&body),
            name,
            body,
            place,
            cues,
            failed_check: false,
        }
    }
}

/// The places a dream rereads: the project's memory, and the collections the
/// project sees when they live on this machine only. Collections kept in
/// `[memory] global_dir` may be shared with other machines, so no dream
/// rewrites them.
pub fn places(
    project: Arc<MemoryStore>,
    state: &StateDir,
    config: &MemoryConfig,
    cwd: &Path,
) -> Vec<(Place, Arc<MemoryStore>)> {
    let mut places = vec![(Place::Project, project)];
    if config.global_dir.is_none() {
        places.extend(
            global::visible(config, cwd)
                .into_iter()
                .filter_map(|collection| {
                    let store = MemoryStore::global(state, &collection, None).ok()?;
                    store
                        .available()
                        .then_some((Place::Collection(collection), store))
                }),
        );
    }
    places
}

/// Applies each planned operation as run `run`'s, written by `model`, in the
/// store its place names. An operation whose notes moved since the dream read
/// them is left out and counted as conflicted; one that fails is left out,
/// counted as failed, and the rest still apply.
pub fn apply(
    plan: &DreamPlan,
    stores: &HashMap<Place, Arc<MemoryStore>>,
    run: i64,
    model: &str,
) -> RunCounts {
    let mut counts = RunCounts {
        proposed: plan.proposed,
        ..RunCounts::default()
    };
    for (index, op) in plan.ops.iter().enumerate() {
        let Some(store) = stores.get(&op.place) else {
            counts.conflicted += 1;
            continue;
        };
        match apply_op(store, op, index, run, model) {
            Ok(true) => counts.applied += 1,
            Ok(false) => counts.conflicted += 1,
            Err(error) => {
                warn!(run, op = index, kind = ?op.kind, %error, "dream operation failed to apply");
                counts.failed += 1;
            }
        }
    }
    counts
}

fn apply_op(
    store: &MemoryStore,
    op: &PlannedOp,
    index: usize,
    run: i64,
    model: &str,
) -> Result<bool, MemoryError> {
    Ok(match op.kind {
        OpKind::Confirm => confirm(store, &op.changes)?,
        _ => {
            let group = ChangeGroup {
                changes: op.changes.clone(),
                origin: EntryOrigin::Dream(run),
                provenance: Provenance {
                    model: (!model.is_empty()).then(|| model.to_owned()),
                    evidence: op.evidence.clone(),
                },
                ledger: Ledger::Applied {
                    run_id: run,
                    op: i64::try_from(index).unwrap_or(i64::MAX),
                    edits: op.edits.clone(),
                },
                now_ms: now_ms(),
            };
            store.apply_group(&group)?.is_some()
        }
    })
}

/// Confirms every note that still holds the body the dream read.
fn confirm(store: &MemoryStore, changes: &[NoteChange]) -> Result<bool, MemoryError> {
    let mut confirmed = true;
    for change in changes {
        let live = store.journal().live(store.scope(), &change.name)?;
        let holds = match change.expected.body {
            Holds::Body(hash) => live.is_some_and(|entry| body_hash(&entry.body) == hash),
            Holds::Any | Holds::Absent => false,
        };
        confirmed &= holds && store.confirm(&change.name)?;
    }
    Ok(confirmed)
}

/// Undoes operation `op` of run `run_id` as one group, provided every note it
/// changed still holds what the run left. `store_for` opens the memory a
/// place names.
pub fn revert_op(
    learning: &LearningStore,
    run_id: i64,
    op: i64,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
    origin: &EntryOrigin,
) -> Result<Reverted, DreamError> {
    let edits: Vec<StoredEdit> = learning
        .edits(run_id)?
        .into_iter()
        .filter(|edit| edit.op == Some(op) && edit.reverted_ms.is_none())
        .collect();
    let Some(first) = edits.first() else {
        return Ok(Reverted::Changed);
    };
    let place = Place::locate(&first.edit.path).0;
    if edits
        .iter()
        .any(|edit| Place::locate(&edit.edit.path).0 != place)
    {
        return Err(DreamError::MixedPlaces { run_id, op });
    }
    let at_ms = now_ms();
    let group = ChangeGroup {
        changes: edits.iter().map(undo).collect(),
        origin: origin.clone(),
        provenance: Provenance::default(),
        ledger: Ledger::Reverted {
            edits: edits.iter().map(|edit| (edit.run_id, edit.seq)).collect(),
            at_ms,
        },
        now_ms: at_ms,
    };
    Ok(match store_for(&place)?.apply_group(&group)? {
        Some(_) => Reverted::Reverted,
        None => Reverted::Changed,
    })
}

/// Undoes every operation of run `run_id` not yet undone, newest first.
/// Returns how many reverted and how many were left alone.
pub fn revert_run(
    learning: &LearningStore,
    run_id: i64,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
    origin: &EntryOrigin,
) -> Result<(usize, usize), DreamError> {
    let mut ops: Vec<i64> = learning
        .edits(run_id)?
        .into_iter()
        .filter(|edit| edit.reverted_ms.is_none())
        .filter_map(|edit| edit.op)
        .collect();
    ops.sort_unstable();
    ops.dedup();
    let (mut reverted, mut changed) = (0, 0);
    for op in ops.into_iter().rev() {
        match revert_op(learning, run_id, op, store_for, origin)? {
            Reverted::Reverted => reverted += 1,
            Reverted::Changed => changed += 1,
        }
    }
    Ok((reverted, changed))
}

/// The change that puts back what `edit` replaced, expecting what it wrote.
fn undo(stored: &StoredEdit) -> NoteChange {
    let edit = &stored.edit;
    let name = Place::locate(&edit.path).1.to_owned();
    if edit.target == CUES_TARGET {
        let cues = |json: &Option<String>| {
            json.as_deref()
                .and_then(|json| serde_json::from_str(json).ok())
                .unwrap_or_default()
        };
        return NoteChange {
            name,
            expected: Expected {
                body: Holds::Any,
                cues: Some(cues(&edit.after)),
            },
            body: BodyChange::Keep,
            cues: Some(cues(&edit.before)),
        };
    }
    debug_assert_eq!(edit.target, LearningTarget::Memory.as_str());
    NoteChange {
        name,
        expected: Expected {
            body: edit.after.as_deref().map_or(Holds::Absent, |after| {
                Holds::Body(body_hash(journal_body(after)))
            }),
            cues: None,
        },
        body: edit
            .before
            .clone()
            .map_or(BodyChange::Remove, BodyChange::Write),
        cues: None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    use caudra_storage::StateDir;
    use caudra_storage::history_search::{HistoryRef, HistoryStream};
    use caudra_storage::id::{ItemId, SessionId};
    use caudra_storage::learning::DREAM;
    use serde_json::json;
    use tempfile::TempDir;

    use super::report::{DreamReport, validate};
    use super::*;
    use crate::learning::apply::Evidence;
    use crate::memory::store::Source;

    const PROJECT: &str = "/work/project";
    const OWNER: &str = "dreamer";
    const LEASE_MS: i64 = 60_000;
    const KEPT: &str = "build.md";
    const DUPLICATE: &str = "building.md";
    const STALE: &str = "wip.md";
    const BLOCKED: &str = "blocked.md";
    const KEPT_BODY: &str = "# Build\nRun make check.\n";
    const DUPLICATE_BODY: &str = "# Building\nRun make check before a commit.\n";
    const STALE_BODY: &str = "# WIP\nCommit abc123 is unpushed.\n";
    const MERGED_BODY: &str = "# Build\nRun make check before a commit.";
    const REVISED_BODY: &str = "# Build\nRun make lint, then make check.";
    const CUE: &str = "compile";
    const MODEL: &str = "dreamer-model";

    struct Fixture {
        _dir: TempDir,
        state: StateDir,
        memory: Arc<MemoryStore>,
        learning: LearningStore,
        evidence: Evidence,
        cited: Vec<String>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let state = StateDir::from_path(dir.path().to_path_buf());
            let memory = MemoryStore::for_cwd(&state, Path::new(PROJECT)).unwrap();
            for (name, body) in [
                (KEPT, KEPT_BODY),
                (DUPLICATE, DUPLICATE_BODY),
                (STALE, STALE_BODY),
            ] {
                memory.write(name, body, &EntryOrigin::External).unwrap();
            }
            let reference = HistoryRef {
                session: SessionId::generate(),
                stream: HistoryStream::Main,
                item: ItemId::generate(),
            };
            let cited = vec![reference.to_string()];
            Self {
                learning: LearningStore::open(&state).unwrap(),
                _dir: dir,
                state,
                memory,
                evidence: Evidence::new([reference]),
                cited,
            }
        }

        fn shown(&self) -> HashMap<String, ShownNote> {
            [KEPT, DUPLICATE, STALE]
                .into_iter()
                .map(|name| {
                    let body = self.body(name).unwrap();
                    (
                        name.to_owned(),
                        ShownNote::new(Place::Project, name.to_owned(), body, Vec::new()),
                    )
                })
                .collect()
        }

        fn body(&self, name: &str) -> Option<String> {
            self.memory
                .journal()
                .live(self.memory.scope(), name)
                .unwrap()
                .map(|entry| entry.body)
        }

        /// Begins a dream run and applies `ops` as its report.
        fn dream(&self, ops: Vec<serde_json::Value>) -> (i64, RunCounts) {
            let run = self
                .learning
                .begin(PROJECT, OWNER, 1, LEASE_MS, 0, DREAM)
                .unwrap()
                .unwrap()
                .id;
            let report = DreamReport {
                ops,
                ..DreamReport::default()
            };
            let exists: HashSet<String> = self.shown().into_keys().collect();
            let plan = validate(&report, &self.shown(), &exists, &self.evidence);
            assert!(plan.dropped.is_empty(), "{:?}", plan.dropped);
            let stores = HashMap::from([(Place::Project, self.memory.clone())]);
            (run, apply(&plan, &stores, run, MODEL))
        }

        fn store_for(&self) -> impl Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError> + '_ {
            |_| Ok(self.memory.clone())
        }

        fn merge(&self) -> serde_json::Value {
            json!({"op": "merge", "from": [KEPT, DUPLICATE], "into": KEPT,
                "content": MERGED_BODY, "evidence": self.cited})
        }
    }

    #[test]
    fn a_merge_applies_whole_and_reverts_whole() {
        let fixture = Fixture::new();

        let (run, counts) = fixture.dream(vec![fixture.merge()]);

        assert_eq!(counts.applied, 1);
        assert_eq!(fixture.body(KEPT), Some(format!("{MERGED_BODY}\n")));
        assert_eq!(fixture.body(DUPLICATE), None);
        let entry = fixture
            .memory
            .journal()
            .live(fixture.memory.scope(), KEPT)
            .unwrap()
            .unwrap();
        assert_eq!(entry.meta.origin, EntryOrigin::Dream(run));
        let edits = fixture.learning.edits(run).unwrap();
        assert!(edits.iter().all(|edit| edit.op == Some(0)), "{edits:?}");

        let reverted = revert_op(
            &fixture.learning,
            run,
            0,
            &fixture.store_for(),
            &EntryOrigin::External,
        );

        assert_eq!(reverted.unwrap(), Reverted::Reverted);
        assert_eq!(fixture.body(KEPT).as_deref(), Some(KEPT_BODY));
        assert_eq!(fixture.body(DUPLICATE).as_deref(), Some(DUPLICATE_BODY));
        assert!(
            fixture
                .learning
                .edits(run)
                .unwrap()
                .iter()
                .all(|edit| edit.reverted_ms.is_some())
        );
    }

    #[test]
    fn a_whole_run_reverts() {
        let fixture = Fixture::new();
        let (run, counts) = fixture.dream(vec![
            json!({"op": "revise", "name": KEPT, "content": REVISED_BODY, "evidence": fixture.cited}),
            json!({"op": "retire", "name": STALE, "evidence": fixture.cited}),
            json!({"op": "keywords", "name": DUPLICATE, "cues": [CUE]}),
        ]);
        assert_eq!(counts.applied, 3);
        assert_eq!(fixture.memory.cues().unwrap()[DUPLICATE], [CUE]);

        let reverted = revert_run(
            &fixture.learning,
            run,
            &fixture.store_for(),
            &EntryOrigin::External,
        );

        assert_eq!(reverted.unwrap(), (3, 0));
        assert_eq!(fixture.body(KEPT).as_deref(), Some(KEPT_BODY));
        assert_eq!(fixture.body(STALE).as_deref(), Some(STALE_BODY));
        assert!(fixture.memory.cues().unwrap().is_empty());
    }

    #[test]
    fn an_operation_that_fails_leaves_the_rest_applied() {
        let fixture = Fixture::new();
        fs::create_dir(notes_dir(&fixture).join(BLOCKED)).unwrap();

        let (_, counts) = fixture.dream(vec![
            json!({"op": "merge", "from": [KEPT, DUPLICATE], "into": BLOCKED,
                "content": MERGED_BODY, "evidence": fixture.cited}),
            json!({"op": "retire", "name": STALE, "evidence": fixture.cited}),
        ]);

        assert_eq!((counts.applied, counts.failed), (1, 1));
        assert_eq!(fixture.body(KEPT).as_deref(), Some(KEPT_BODY));
        assert_eq!(fixture.body(DUPLICATE).as_deref(), Some(DUPLICATE_BODY));
        assert_eq!(fixture.body(STALE), None);
    }

    #[test]
    fn a_note_changed_since_leaves_the_revert_alone() {
        let fixture = Fixture::new();
        let (run, _) = fixture.dream(vec![fixture.merge()]);
        fixture
            .memory
            .write(KEPT, REVISED_BODY, &EntryOrigin::External)
            .unwrap();

        let reverted = revert_op(
            &fixture.learning,
            run,
            0,
            &fixture.store_for(),
            &EntryOrigin::External,
        );

        assert_eq!(reverted.unwrap(), Reverted::Changed);
        assert_eq!(fixture.body(DUPLICATE), None);
    }

    #[test]
    fn a_retired_note_forgotten_since_stays_forgotten() {
        let fixture = Fixture::new();
        let (run, _) = fixture.dream(vec![
            json!({"op": "retire", "name": STALE, "evidence": fixture.cited}),
        ]);
        fixture.memory.forget(STALE).unwrap();

        let reverted = revert_op(
            &fixture.learning,
            run,
            0,
            &fixture.store_for(),
            &EntryOrigin::External,
        );

        assert_eq!(reverted.unwrap(), Reverted::Changed);
        assert_eq!(fixture.body(STALE), None);
        assert!(!notes_dir(&fixture).join(STALE).exists());
    }

    #[test]
    fn an_interrupted_merge_is_put_back() {
        let fixture = Fixture::new();
        let shown = fixture.shown();
        let report = DreamReport {
            ops: vec![fixture.merge()],
            ..DreamReport::default()
        };
        let exists: HashSet<String> = shown.keys().cloned().collect();
        let plan = validate(&report, &shown, &exists, &fixture.evidence);
        let group = ChangeGroup {
            changes: plan.ops[0].changes.clone(),
            origin: EntryOrigin::Dream(1),
            provenance: Provenance::default(),
            ledger: Ledger::Silent,
            now_ms: now_ms(),
        };
        let dir = notes_dir(&fixture);
        let crashed = fixture
            .memory
            .journal()
            .apply_group(fixture.memory.scope(), &group, || {
                fs::write(dir.join(KEPT), format!("{MERGED_BODY}\n"))?;
                Err(io::Error::other("the process stopped mid-merge"))
            });
        assert!(crashed.is_err());

        let reopened = MemoryStore::open(
            &fixture.state,
            fixture.memory.scope().to_owned(),
            Source::Local(dir.clone()),
        )
        .unwrap();
        reopened.reconcile().unwrap();

        assert_eq!(fs::read_to_string(dir.join(KEPT)).unwrap(), KEPT_BODY);
        assert_eq!(fixture.body(KEPT).as_deref(), Some(KEPT_BODY));
        assert_eq!(fixture.body(DUPLICATE).as_deref(), Some(DUPLICATE_BODY));
    }

    fn notes_dir(fixture: &Fixture) -> PathBuf {
        let Source::Local(dir) = fixture.memory.source() else {
            panic!("{PROJECT} keeps its notes on this machine");
        };
        dir.clone()
    }
}
