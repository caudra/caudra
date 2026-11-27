//! Dreaming: a learning run that rereads a few notes beside the history that
//! bears on them, and revises, merges, retires, confirms or gives cue words
//! to them. Each operation applies whole through the memory journal as the
//! run's, and reverts whole.

pub mod anchors;
pub mod index;
pub mod prompt;
pub mod report;
pub mod worklist;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use caudra_config::{LearningTarget, MemoryConfig};
use caudra_storage::StateDir;
use caudra_storage::learning::{LearningEdit, LearningStore, Proposal, StoredEdit};
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_groups::{
    BodyChange, ChangeGroup, Expected, Holds, Ledger, NoteChange, Verified,
};
use caudra_storage::memory_index::IndexWriter;
use caudra_storage::memory_journal::{EntryOrigin, Provenance, body_hash};
use caudra_storage::sessions::SessionError;
use thiserror::Error;
use tracing::warn;

use self::index::PlannedIndex;
use self::report::{CUES_TARGET, DreamPlan, OpKind, PlannedOp, VERIFIED_TARGET};
use super::apply::{Dropped, GLOBAL_PATH_SEPARATOR, Reverted, RunCounts, global_note};
use super::skills::{self, SKILL_TARGET, SkillError};
use crate::memory::global;
use crate::memory::store::{MemoryError, MemoryStore, Source, journal_body, now_ms};

pub const MARKDOWN_SUFFIX: &str = ".md";

#[derive(Debug, Error)]
pub enum DreamError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Skill(#[from] SkillError),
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
    /// A cheap check of what it names failed, which backs a revision on its
    /// own.
    pub failed_check: bool,
    /// The duplicate cluster it was shown in, the only notes it may merge with.
    pub cluster: Option<Cluster>,
    /// Who wrote its live version: a change to a note a person wrote or
    /// brought in waits for the user.
    pub origin: EntryOrigin,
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
            cluster: None,
            origin: EntryOrigin::External,
        }
    }
}

/// A duplicate cluster as one of its notes sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cluster {
    /// The address of the note the others were found beside.
    pub head: String,
    /// Whether a quick judgement found this note a duplicate of the head,
    /// superseding it, or a problem record refining it; `None` when nothing
    /// judged it.
    pub judged: Option<bool>,
}

/// How long a collection waits between dreams, whichever project dreams it.
pub const COLLECTION_DREAM_EVERY_MS: i64 = 24 * 60 * 60 * 1000;

/// What a dream may reread and rewrite, and which of it the decision engine
/// may read. Every rule global memory sets for dreams is in [`reach`].
pub struct Reach {
    pub places: Vec<(Place, Arc<MemoryStore>)>,
    collection_decisions: bool,
}

impl Reach {
    /// Whether the decision engine may read notes in `place`.
    pub fn decides(&self, place: &Place) -> bool {
        match place {
            Place::Project => true,
            Place::Collection(_) => self.collection_decisions,
        }
    }
}

/// The places a dream of the project at `cwd` reaches: its own memory, and
/// the collection it writes global notes to, when
/// - the session reads global memory at all (`no_global_memory` is off),
/// - the collection lives on this machine only, not in `[memory] global_dir`
///   where other machines may share it,
/// - the project's own notes are on this machine, not in a document store,
/// - and no dream took the collection within a day, from any project.
///
/// The decision engine reads a collection's notes only with
/// `[memory] global_decisions`.
pub fn reach(
    project: Arc<MemoryStore>,
    state: &StateDir,
    config: &MemoryConfig,
    no_global_memory: bool,
    cwd: &Path,
    now_ms: i64,
) -> Reach {
    let local = matches!(project.source(), Source::Local(_));
    let mut places = vec![(Place::Project, project)];
    let target = global::visible(config, cwd)
        .into_iter()
        .next()
        .filter(|_| !no_global_memory && config.global_dir.is_none() && local);
    places.extend(target.and_then(|collection| {
        let store = MemoryStore::global(state, &collection, None).ok()?;
        let dreamed = store
            .journal()
            .dreamed_since(store.scope(), now_ms - COLLECTION_DREAM_EVERY_MS)
            .unwrap_or(true);
        let mirrored = store.journal().mirrors(collection.as_str()).unwrap_or(true);
        (store.available() && !dreamed && !mirrored)
            .then_some((Place::Collection(collection), store))
    }));
    Reach {
        places,
        collection_decisions: config.global_decisions,
    }
}

/// Records each note run `run_id` was shown as reread at `now_ms`, in its
/// live version when that is the one shown or the one the run wrote. A note
/// someone else changed since stays due. False when a place could not record
/// its notes, which then stay on the worklist.
pub fn mark_dreamed(
    shown: &HashMap<String, ShownNote>,
    stores: &HashMap<Place, Arc<MemoryStore>>,
    run_id: i64,
    now_ms: i64,
) -> bool {
    let mut rested = true;
    for (place, store) in stores {
        let reread: Vec<(String, [u8; 32])> = shown
            .values()
            .filter(|note| &note.place == place)
            .filter_map(|note| {
                let live = store.journal().live(store.scope(), &note.name).ok()??;
                let hash = body_hash(&live.body);
                (hash == note.hash || live.meta.origin == EntryOrigin::Dream(run_id))
                    .then(|| (note.name.clone(), hash))
            })
            .collect();
        if let Err(error) = store.journal().mark_dreamed(store.scope(), &reread, now_ms) {
            warn!(scope = store.scope(), %error, "dreamed notes not recorded");
            rested = false;
        }
    }
    rested
}

/// The dream run that applies a plan: its id, the owner of the lease it runs
/// under, and the model that wrote the plan.
pub struct Dreamer<'a> {
    pub run_id: i64,
    pub owner: &'a str,
    pub model: &'a str,
}

/// Applies each planned operation as `dreamer`'s in the store its place
/// names. An operation whose notes moved since the dream read them, or that
/// the run no longer holds, is left out and counted as conflicted; one that
/// fails is left out, counted as failed, and the rest still apply.
pub fn apply(
    plan: &DreamPlan,
    stores: &HashMap<Place, Arc<MemoryStore>>,
    dreamer: &Dreamer<'_>,
) -> RunCounts {
    let mut counts = RunCounts {
        proposed: plan.proposed,
        ..RunCounts::default()
    };
    let run = dreamer.run_id;
    for (index, op) in plan.ops.iter().enumerate() {
        let Some(store) = stores.get(&op.place) else {
            counts.conflicted += 1;
            continue;
        };
        match apply_op(store, op, index, dreamer) {
            Ok(true) if op.proposal => counts.awaiting += 1,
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

/// Replaces the project's topic index with the rows `index` holds, while
/// `dreamer` still holds its run, and counts the rows stored. Returns the
/// rows left out because a note they name changed while the dream ran.
pub fn apply_index(
    index: &PlannedIndex,
    stores: &HashMap<Place, Arc<MemoryStore>>,
    dreamer: &Dreamer<'_>,
    counts: &mut RunCounts,
) -> Vec<Dropped> {
    let Some(store) = stores.get(&Place::Project) else {
        counts.conflicted += 1;
        return Vec::new();
    };
    let writer = IndexWriter {
        run_id: dreamer.run_id,
        owner: dreamer.owner,
        now_ms: now_ms(),
    };
    match store
        .journal()
        .replace_index(store.scope(), &index.rows, &index.read, Some(&writer))
    {
        Ok(Some(replaced)) => {
            counts.indexed = replaced.stored;
            replaced
                .moved
                .iter()
                .map(|topic| index::drop_reason(topic, index::MOVED))
                .collect()
        }
        Ok(None) => {
            counts.conflicted += 1;
            Vec::new()
        }
        Err(error) => {
            warn!(run = dreamer.run_id, %error, "dream index failed to apply");
            counts.failed += 1;
            Vec::new()
        }
    }
}

fn apply_op(
    store: &MemoryStore,
    op: &PlannedOp,
    index: usize,
    dreamer: &Dreamer<'_>,
) -> Result<bool, MemoryError> {
    let now = now_ms();
    let (changes, edits) = match op.kind {
        OpKind::Confirm => verify(store, op, now)?,
        _ => (op.changes.clone(), op.edits.clone()),
    };
    let group = ChangeGroup {
        changes,
        origin: EntryOrigin::Dream(dreamer.run_id),
        provenance: Provenance {
            model: (!dreamer.model.is_empty()).then(|| dreamer.model.to_owned()),
            evidence: op.evidence.clone(),
        },
        ledger: Ledger::Applied {
            run_id: dreamer.run_id,
            owner: dreamer.owner.to_owned(),
            op: op_index(index),
            edits,
        },
        now_ms: now,
    };
    Ok(match op.proposal {
        true => store.journal().propose(store.scope(), &group)?,
        false => store.apply_group(&group)?.is_some(),
    })
}

/// The changes and edits that mark each note of a confirm as found still
/// true at `now`, from when it last was.
fn verify(
    store: &MemoryStore,
    op: &PlannedOp,
    now: i64,
) -> Result<(Vec<NoteChange>, Vec<LearningEdit>), MemoryError> {
    let accesses = store.accesses()?;
    let evidence = serde_json::to_string(&op.evidence).unwrap_or_default();
    Ok(op
        .changes
        .iter()
        .map(|change| {
            let from = accesses
                .get(&change.name)
                .and_then(|access| access.last_verified_ms);
            let verified = Verified {
                from,
                to: Some(now),
            };
            let edit = LearningEdit {
                target: VERIFIED_TARGET.to_owned(),
                path: op.place.address(&change.name),
                before: from.map(|ms| ms.to_string()),
                after: Some(now.to_string()),
                evidence: evidence.clone(),
            };
            let change = NoteChange {
                verified: Some(verified),
                ..change.clone()
            };
            (change, edit)
        })
        .unzip())
}

fn op_index(index: usize) -> i64 {
    i64::try_from(index).unwrap_or(i64::MAX)
}

/// Undoes operation `op` of run `run_id` as one group, provided every note it
/// changed, or the skill file an accepted draft wrote, still holds what the
/// run left. `store_for` opens the memory a place names.
pub fn revert_op(
    learning: &LearningStore,
    run_id: i64,
    op: i64,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<Reverted, DreamError> {
    let skill = learning
        .edits(run_id)?
        .into_iter()
        .find(|edit| edit.op == Some(op) && edit.standing() && edit.edit.target == SKILL_TARGET);
    if let Some(skill) = skill {
        let reverted = skills::revert(&skill.edit).map_err(SkillError::from)?;
        if reverted == Reverted::Reverted {
            learning.mark_reverted(run_id, skill.seq, now_ms())?;
        }
        return Ok(reverted);
    }
    Ok(match revert(learning, run_id, Some(op), store_for)? {
        (_, true) => Reverted::Reverted,
        (_, false) => Reverted::Changed,
    })
}

/// Undoes every operation of run `run_id` not yet undone, all together or,
/// when any note one changed moved since, none, and drops the index rows it
/// wrote, which then count as one operation. Returns how many operations
/// were reverted and how many were left as they are.
pub fn revert_run(
    learning: &LearningStore,
    run_id: i64,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<(usize, usize), DreamError> {
    let (ops, reverted) = revert(learning, run_id, None, store_for)?;
    if ops > 0 && !reverted {
        return Ok((0, ops));
    }
    let project = store_for(&Place::Project)?;
    let index = project
        .journal()
        .drop_run_index(project.scope(), run_id)
        .map_err(MemoryError::from)?;
    Ok((ops + usize::from(index > 0), 0))
}

/// Undoes the standing edits of operation `op` of run `run_id`, or of every
/// operation, as one step across the places they changed, journaled as the
/// run's undoing. Returns how many operations that covers and whether they
/// were undone.
fn revert(
    learning: &LearningStore,
    run_id: i64,
    op: Option<i64>,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<(usize, bool), DreamError> {
    let edits: Vec<StoredEdit> = learning
        .edits(run_id)?
        .into_iter()
        .filter(|edit| {
            edit.standing()
                && edit.op.is_some()
                && edit.edit.target != SKILL_TARGET
                && op.is_none_or(|op| edit.op == Some(op))
        })
        .collect();
    let ops = edits
        .iter()
        .filter_map(|edit| edit.op)
        .collect::<BTreeSet<_>>()
        .len();
    if edits.is_empty() {
        return Ok((ops, false));
    }
    let mut places: HashMap<Place, Vec<&StoredEdit>> = HashMap::new();
    for edit in &edits {
        places
            .entry(Place::locate(&edit.edit.path).0)
            .or_default()
            .push(edit);
    }
    let at_ms = now_ms();
    let mut parts = Vec::new();
    for (place, edits) in &places {
        let group = ChangeGroup {
            changes: edits.iter().map(|edit| undo(edit)).collect(),
            origin: EntryOrigin::Revert(run_id),
            provenance: Provenance::default(),
            ledger: Ledger::Reverted {
                edits: edits.iter().map(|edit| (edit.run_id, edit.seq)).collect(),
                at_ms,
            },
            now_ms: at_ms,
        };
        parts.push((store_for(place)?, group));
    }
    let parts: Vec<(&MemoryStore, &ChangeGroup)> = parts
        .iter()
        .map(|(store, group)| (store.as_ref(), group))
        .collect();
    Ok((ops, MemoryStore::apply_together(&parts)?.is_some()))
}

/// Applies the open proposal of operation `op` of run `run_id`, provided every
/// note it changes still holds what the dream read, or the skill file a draft
/// writes still holds what the draft was made from. False when one moved, or
/// the proposal is no longer open.
pub fn accept_op(
    learning: &LearningStore,
    run_id: i64,
    op: i64,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<bool, DreamError> {
    let edits: Vec<StoredEdit> = learning
        .edits(run_id)?
        .into_iter()
        .filter(|edit| edit.op == Some(op) && edit.proposal == Some(Proposal::Open))
        .collect();
    if edits.iter().any(|edit| edit.edit.target == SKILL_TARGET) {
        return Ok(skills::accept(learning, run_id, op)?);
    }
    let Some(place) = one_place(&edits, run_id, op)? else {
        return Ok(false);
    };
    let evidence = edits
        .iter()
        .flat_map(|edit| {
            serde_json::from_str::<Vec<String>>(&edit.edit.evidence).unwrap_or_default()
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let group = ChangeGroup {
        changes: edits.iter().map(redo).collect(),
        origin: EntryOrigin::Dream(run_id),
        provenance: Provenance {
            model: None,
            evidence,
        },
        ledger: Ledger::Accepted {
            edits: edits.iter().map(|edit| (edit.run_id, edit.seq)).collect(),
        },
        now_ms: now_ms(),
    };
    Ok(store_for(&place)?.apply_group(&group)?.is_some())
}

/// The one place `edits` change notes in, `None` when there are none.
fn one_place(edits: &[StoredEdit], run_id: i64, op: i64) -> Result<Option<Place>, DreamError> {
    let Some(first) = edits.first() else {
        return Ok(None);
    };
    let place = Place::locate(&first.edit.path).0;
    match edits
        .iter()
        .all(|edit| Place::locate(&edit.edit.path).0 == place)
    {
        true => Ok(Some(place)),
        false => Err(DreamError::MixedPlaces { run_id, op }),
    }
}

/// The change a proposed `edit` makes, expecting what the dream read.
fn redo(stored: &StoredEdit) -> NoteChange {
    let edit = &stored.edit;
    NoteChange {
        name: Place::locate(&edit.path).1.to_owned(),
        expected: Expected {
            body: edit.before.as_deref().map_or(Holds::Absent, |before| {
                Holds::Body(body_hash(journal_body(before)))
            }),
            cues: None,
        },
        body: edit
            .after
            .clone()
            .map_or(BodyChange::Remove, BodyChange::Write),
        cues: None,
        verified: None,
    }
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
            verified: None,
        };
    }
    if edit.target == VERIFIED_TARGET {
        let at = |ms: &Option<String>| ms.as_deref().and_then(|ms| ms.parse().ok());
        return NoteChange {
            name,
            expected: Expected {
                body: Holds::Any,
                cues: None,
            },
            body: BodyChange::Keep,
            cues: None,
            verified: Some(Verified {
                from: at(&edit.after),
                to: at(&edit.before),
            }),
        };
    }
    debug_assert_eq!(edit.target, LearningTarget::Memory.as_str());
    NoteChange {
        name,
        expected: Expected {
            body: edit
                .after
                .as_deref()
                .map_or(Holds::RemovedBy(stored.run_id), |after| {
                    Holds::Body(body_hash(journal_body(after)))
                }),
            cues: None,
        },
        body: edit
            .before
            .clone()
            .map_or(BodyChange::Remove, BodyChange::Write),
        cues: None,
        verified: None,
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
    use caudra_storage::learning::{DREAM, FinishedRun};
    use caudra_storage::local_documents::LocalDocumentStore;
    use caudra_storage::memory_index::IndexRow;
    use caudra_workspace::ProjectKey;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::report::{
        CLUSTER_PREFIX, DreamReport, JUDGED_DISTINCT, LOSSY, NOT_DUPLICATES, STATUS_FROM_FILES,
        UNSETTLED, UNSUPPORTED, Unresolved, validate,
    };
    use super::*;
    use crate::learning::apply::{Evidence, NO_EVIDENCE};
    use crate::learning::problem;
    use crate::learning::pump::LEARNED;
    use crate::memory::global::tests::rules;

    const PROJECT: &str = "/work/project";
    const OWNER: &str = "dreamer";
    const OTHER_OWNER: &str = "another-process";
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
    const SESSION: &str = "ses_writer";
    const TARGET: &str = "work";
    const ALSO_SEEN: &str = "team";
    const HUB: &str = "hub-a";
    const NODE: &str = "node-a";
    const PROJECT_PATTERN: &str = "/work/**";
    const SHARED_DIR: &str = "synced";
    const DOCUMENT_PROJECT: &str = "remote-project";
    const NOW_MS: i64 = 1_800_000_000_000;
    const CRASHED: &str = "the process stopped mid-change";
    const INDEX_TOPIC: &str = "build";
    const INDEX_CUE: &str = "compile before a commit";
    const BROKEN_PROBLEM: &str = "# Problem: the build is slow\nNobody knows why.";
    const DETAILED_BODY: &str = "# Build\nRun make check before every commit because the guest wasm must rebuild first.\nWhy: the linker rejects stale wasm artifacts after switching between worktrees.\nGotcha: sccache hides the failure until a second clean build reruns everything.\n";
    const STATUS_LINE: &str = "The release pipeline rework sits unpushed awaiting reviewers, approvals, benchmarks, signatures and packaging fixes.\n";
    const REWORDED_BODY: &str = "# Build\nBecause the guest wasm must rebuild first, run make check before every commit.\nWhy: after switching between worktrees the linker rejects stale wasm artifacts.\nGotcha: until a second clean build reruns everything, sccache hides the failure.\n";
    const READ_FILE: &str = "file:src/build.rs:3";
    const UNREAD_FILE: &str = "file:src/gone.rs";
    const STATUS_DROPPED: &str = "# WIP\nThe fix for the build lives in src/build.rs.";
    const STATUS_REWORDED: &str = "# WIP\nCommit abc123 is merged.";
    const STATUS_KEPT: &str = "# WIP\nCommit abc123 is unpushed.\nRun make check first.";

    /// What a revision cites.
    enum Backing {
        Files,
        History,
        HistoryAndFiles,
        FailedCheck,
    }

    fn session_origin() -> EntryOrigin {
        EntryOrigin::Session(SESSION.to_owned())
    }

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
                memory.write(name, body, &session_origin()).unwrap();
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
                    let entry = self
                        .memory
                        .journal()
                        .live(self.memory.scope(), name)
                        .unwrap()
                        .unwrap();
                    let mut shown =
                        ShownNote::new(Place::Project, name.to_owned(), entry.body, Vec::new());
                    shown.origin = entry.meta.origin;
                    shown.cluster = (name != STALE).then(|| Cluster {
                        head: KEPT.to_owned(),
                        judged: None,
                    });
                    (name.to_owned(), shown)
                })
                .collect()
        }

        fn plan(
            &self,
            op: serde_json::Value,
            shown: &HashMap<String, ShownNote>,
            unresolved: &[&str],
        ) -> DreamPlan {
            let report = DreamReport {
                ops: vec![op],
                unresolved: unresolved
                    .iter()
                    .map(|name| Unresolved {
                        name: (*name).to_owned(),
                        reason: String::new(),
                    })
                    .collect(),
                ..DreamReport::default()
            };
            let exists: HashSet<String> = shown.keys().cloned().collect();
            let files = HashSet::from([READ_FILE.to_owned()]);
            validate(&report, shown, &exists, &self.evidence, &files)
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
            let run = self.begin();
            (run, self.apply(ops, run))
        }

        /// Begins a dream run that claims every note.
        fn begin(&self) -> i64 {
            let now = now_ms();
            let run = self
                .learning
                .begin(PROJECT, OWNER, now, LEASE_MS, 0, DREAM, None)
                .unwrap()
                .unwrap()
                .id;
            let names = [KEPT, DUPLICATE, STALE].map(str::to_owned);
            self.memory
                .journal()
                .claim_notes(self.memory.scope(), &names, run, now, now + LEASE_MS)
                .unwrap();
            run
        }

        /// Applies `ops` as run `run`'s report.
        fn apply(&self, ops: Vec<serde_json::Value>, run: i64) -> RunCounts {
            let report = DreamReport {
                ops,
                ..DreamReport::default()
            };
            let exists: HashSet<String> = self.shown().into_keys().collect();
            let plan = validate(
                &report,
                &self.shown(),
                &exists,
                &self.evidence,
                &HashSet::new(),
            );
            assert!(plan.dropped.is_empty(), "{:?}", plan.dropped);
            let stores = HashMap::from([(Place::Project, self.memory.clone())]);
            let dreamer = Dreamer {
                run_id: run,
                owner: OWNER,
                model: MODEL,
            };
            apply(&plan, &stores, &dreamer)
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

        let reverted = revert_op(&fixture.learning, run, 0, &fixture.store_for());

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
    fn an_index_holds_over_the_dreams_own_changes_and_goes_with_the_run_undone() {
        let fixture = Fixture::new();
        let run = fixture.begin();
        let shown = fixture.shown();
        let read = fixture
            .memory
            .current()
            .unwrap()
            .into_iter()
            .map(|entry| (entry.meta.name, entry.meta.seq))
            .collect();
        let mut plan = fixture.plan(fixture.merge(), &shown, &[]);
        plan.index = Some(PlannedIndex {
            rows: vec![IndexRow {
                topic: INDEX_TOPIC.to_owned(),
                cue: INDEX_CUE.to_owned(),
                names: vec![KEPT.to_owned()],
            }],
            read,
        });
        let stores = HashMap::from([(Place::Project, fixture.memory.clone())]);
        let dreamer = Dreamer {
            run_id: run,
            owner: OWNER,
            model: MODEL,
        };
        let current = || -> Vec<bool> {
            let index = fixture.memory.journal().index(fixture.memory.scope());
            index.unwrap().iter().map(|stored| stored.current).collect()
        };

        let mut counts = apply(&plan, &stores, &dreamer);
        let moved = apply_index(plan.index.as_ref().unwrap(), &stores, &dreamer, &mut counts);

        assert!(moved.is_empty());
        assert_eq!((counts.applied, counts.indexed), (1, 1));
        assert_eq!(current(), [true]);
        assert_eq!(
            revert_run(&fixture.learning, run, &fixture.store_for()).unwrap(),
            (2, 0)
        );
        assert!(current().is_empty());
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

        let reverted = revert_run(&fixture.learning, run, &fixture.store_for());

        assert_eq!(reverted.unwrap(), (3, 0));
        assert_eq!(fixture.body(KEPT).as_deref(), Some(KEPT_BODY));
        assert_eq!(fixture.body(STALE).as_deref(), Some(STALE_BODY));
        assert!(fixture.memory.cues().unwrap().is_empty());
        let restored = fixture
            .memory
            .journal()
            .live(fixture.memory.scope(), KEPT)
            .unwrap()
            .unwrap();
        assert_eq!(restored.meta.origin, EntryOrigin::Revert(run));
    }

    #[test]
    fn a_retired_note_comes_back_with_its_counts() {
        let fixture = Fixture::new();
        fixture.memory.count_recalls(&[STALE]).unwrap();
        let (run, _) = fixture.dream(vec![
            json!({"op": "retire", "name": STALE, "evidence": fixture.cited}),
        ]);
        assert!(!fixture.memory.accesses().unwrap().contains_key(STALE));

        revert_run(&fixture.learning, run, &fixture.store_for()).unwrap();

        assert_eq!(fixture.memory.accesses().unwrap()[STALE].recalled, 1);
    }

    #[test]
    fn a_later_edit_to_one_note_leaves_the_whole_run_alone() {
        let fixture = Fixture::new();
        let (run, _) = fixture.dream(vec![
            json!({"op": "revise", "name": KEPT, "content": REVISED_BODY, "evidence": fixture.cited}),
            json!({"op": "retire", "name": STALE, "evidence": fixture.cited}),
        ]);
        fixture
            .memory
            .write(KEPT, KEPT_BODY, &session_origin())
            .unwrap();

        let reverted = revert_run(&fixture.learning, run, &fixture.store_for());

        assert_eq!(reverted.unwrap(), (0, 2));
        assert_eq!(fixture.body(STALE), None);
        assert!(
            fixture
                .learning
                .edits(run)
                .unwrap()
                .iter()
                .all(StoredEdit::standing)
        );
    }

    #[test]
    fn a_confirm_is_recorded_and_reverts() {
        let fixture = Fixture::new();
        let verified = |fixture: &Fixture| {
            fixture
                .memory
                .accesses()
                .unwrap()
                .get(KEPT)
                .and_then(|access| access.last_verified_ms)
        };

        let (run, counts) = fixture.dream(vec![
            json!({"op": "confirm", "name": KEPT, "evidence": fixture.cited}),
        ]);

        assert_eq!(counts.applied, 1);
        assert!(verified(&fixture).is_some());
        assert_eq!(
            fixture.learning.edits(run).unwrap()[0].edit.target,
            VERIFIED_TARGET
        );
        assert_eq!(
            revert_op(&fixture.learning, run, 0, &fixture.store_for()).unwrap(),
            Reverted::Reverted
        );
        assert_eq!(verified(&fixture), None);
    }

    #[test]
    fn a_change_to_a_hand_written_note_waits_to_be_accepted() {
        let fixture = Fixture::new();
        fixture
            .memory
            .write(STALE, STALE_BODY.trim_end(), &EntryOrigin::External)
            .unwrap();

        let (run, counts) = fixture.dream(vec![
            json!({"op": "revise", "name": STALE, "content": REVISED_BODY, "evidence": fixture.cited}),
            json!({"op": "retire", "name": DUPLICATE, "evidence": fixture.cited}),
        ]);

        assert_eq!((counts.applied, counts.awaiting), (1, 1));
        assert_eq!(fixture.body(STALE).as_deref(), Some(STALE_BODY.trim_end()));
        assert_eq!(fixture.body(DUPLICATE), None);
        assert_eq!(
            revert_run(&fixture.learning, run, &fixture.store_for(),).unwrap(),
            (1, 0)
        );
        assert!(accept_op(&fixture.learning, run, 0, &fixture.store_for()).unwrap());
        assert_eq!(fixture.body(STALE), Some(format!("{REVISED_BODY}\n")));
        assert_eq!(
            fixture
                .memory
                .journal()
                .live(fixture.memory.scope(), STALE)
                .unwrap()
                .unwrap()
                .meta
                .origin,
            EntryOrigin::Dream(run)
        );
        assert!(!accept_op(&fixture.learning, run, 0, &fixture.store_for()).unwrap());
    }

    #[test_case(EntryOrigin::External => (0, 1) ; "edited_outside_caudra")]
    #[test_case(EntryOrigin::Revert(1) => (0, 1) ; "brought_back_by_a_revert")]
    #[test_case(EntryOrigin::Import => (1, 0) ; "imported")]
    #[test_case(EntryOrigin::Synced => (0, 1) ; "written_on_another_machine")]
    fn which_changes_wait_to_be_accepted(origin: EntryOrigin) -> (usize, usize) {
        let fixture = Fixture::new();
        fixture
            .memory
            .write(STALE, STALE_BODY.trim_end(), &origin)
            .unwrap();

        let (_, counts) = fixture.dream(vec![
            json!({"op": "revise", "name": STALE, "content": REVISED_BODY, "evidence": fixture.cited}),
        ]);

        (counts.applied, counts.awaiting)
    }

    #[test_case(MERGED_BODY => (0, 1) ; "a_summary_that_drops_the_why")]
    #[test_case(REWORDED_BODY => (1, 0) ; "a_rewording")]
    #[test_case(DETAILED_BODY => (1, 0) ; "dropping_only_a_status_line")]
    fn which_revisions_drop_too_much_to_apply(content: &str) -> (usize, usize) {
        let fixture = Fixture::new();
        fixture
            .memory
            .write(
                KEPT,
                &format!("{DETAILED_BODY}{STATUS_LINE}"),
                &session_origin(),
            )
            .unwrap();
        let revise = json!({"op": "revise", "name": KEPT, "content": content,
            "evidence": fixture.cited});
        let planned = &fixture.plan(revise.clone(), &fixture.shown(), &[]).ops[0];
        assert_eq!(
            planned.proposal,
            planned.evidence.contains(&LOSSY.to_owned())
        );

        let (_, counts) = fixture.dream(vec![revise]);

        (counts.applied, counts.awaiting)
    }

    #[test_case(Backing::Files, STATUS_DROPPED => true ; "files_alone_drop_a_status")]
    #[test_case(Backing::Files, STATUS_REWORDED => true ; "files_alone_reword_a_status")]
    #[test_case(Backing::Files, STATUS_KEPT => false ; "files_alone_keep_the_status")]
    #[test_case(Backing::History, STATUS_DROPPED => false ; "history")]
    #[test_case(Backing::HistoryAndFiles, STATUS_DROPPED => false ; "history_and_files")]
    #[test_case(Backing::FailedCheck, STATUS_DROPPED => false ; "a_failed_check")]
    fn a_status_change_only_files_back_waits_for_review(backing: Backing, content: &str) -> bool {
        let fixture = Fixture::new();
        let mut shown = fixture.shown();
        let evidence = match backing {
            Backing::Files => vec![READ_FILE.to_owned()],
            Backing::History => fixture.cited.clone(),
            Backing::HistoryAndFiles => {
                [fixture.cited.clone(), vec![READ_FILE.to_owned()]].concat()
            }
            Backing::FailedCheck => {
                shown.get_mut(STALE).unwrap().failed_check = true;
                Vec::new()
            }
        };

        let plan = fixture.plan(
            json!({"op": "revise", "name": STALE, "content": content, "evidence": evidence}),
            &shown,
            &[],
        );

        let planned = &plan.ops[0];
        assert_eq!(
            planned.proposal,
            planned.evidence.contains(&STATUS_FROM_FILES.to_owned())
        );
        planned.proposal
    }

    #[test]
    fn a_merge_that_drops_one_notes_detail_waits_to_be_accepted() {
        let fixture = Fixture::new();
        fixture
            .memory
            .write(DUPLICATE, DETAILED_BODY, &session_origin())
            .unwrap();

        let (_, counts) = fixture.dream(vec![fixture.merge()]);

        assert_eq!((counts.applied, counts.awaiting), (0, 1));
        assert_eq!(fixture.body(DUPLICATE).as_deref(), Some(DETAILED_BODY));
    }

    #[test]
    fn a_proposal_whose_note_moved_or_was_rejected_never_applies() {
        let fixture = Fixture::new();
        fixture
            .memory
            .write(STALE, STALE_BODY.trim_end(), &EntryOrigin::External)
            .unwrap();
        let (run, _) = fixture.dream(vec![
            json!({"op": "retire", "name": STALE, "evidence": fixture.cited}),
        ]);
        fixture
            .memory
            .write(STALE, REVISED_BODY, &EntryOrigin::External)
            .unwrap();

        assert!(!accept_op(&fixture.learning, run, 0, &fixture.store_for()).unwrap());
        assert!(fixture.learning.reject(run, 0).unwrap());
        assert!(!fixture.learning.reject(run, 0).unwrap());
        assert_eq!(fixture.body(STALE).as_deref(), Some(REVISED_BODY));
    }

    #[test]
    fn a_merge_outside_one_duplicate_cluster_is_refused() {
        let fixture = Fixture::new();
        let shown = fixture.shown();

        let plan = fixture.plan(
            json!({"op": "merge", "from": [KEPT, STALE], "into": KEPT,
                "content": MERGED_BODY, "evidence": fixture.cited}),
            &shown,
            &[],
        );

        assert_eq!(plan.dropped[0].reason, NOT_DUPLICATES);
    }

    #[test]
    fn a_merge_of_notes_judged_distinct_is_refused() {
        let fixture = Fixture::new();
        let mut shown = fixture.shown();
        shown.get_mut(DUPLICATE).unwrap().cluster = Some(Cluster {
            head: KEPT.to_owned(),
            judged: Some(false),
        });
        shown.remove(STALE);

        let plan = fixture.plan(
            json!({"op": "merge", "from": [KEPT, DUPLICATE], "into": KEPT, "content": MERGED_BODY}),
            &shown,
            &[],
        );

        assert_eq!(plan.dropped[0].reason, JUDGED_DISTINCT);
    }

    #[test]
    fn a_merge_without_history_records_its_cluster() {
        let fixture = Fixture::new();
        let mut shown = fixture.shown();
        shown.remove(STALE);

        let plan = fixture.plan(
            json!({"op": "merge", "from": [DUPLICATE], "into": KEPT, "content": MERGED_BODY}),
            &shown,
            &[],
        );

        assert!(plan.dropped.is_empty(), "{:?}", plan.dropped);
        assert_eq!(
            plan.ops[0].evidence,
            [format!("{CLUSTER_PREFIX}{KEPT}, {DUPLICATE}")]
        );
    }

    #[test]
    fn a_revise_that_breaks_a_problem_record_is_refused() {
        let fixture = Fixture::new();
        let shown = fixture.shown();

        let plan = fixture.plan(
            json!({"op": "revise", "name": KEPT, "content": BROKEN_PROBLEM,
                "evidence": fixture.cited}),
            &shown,
            &[],
        );

        assert!(plan.ops.is_empty());
        assert_eq!(plan.dropped[0].reason, problem::MALFORMED_PROBLEM);
    }

    #[test_case("revise", READ_FILE, None ; "a_revision")]
    #[test_case("confirm", READ_FILE, None ; "a_confirmation")]
    #[test_case("retire", READ_FILE, Some(UNSUPPORTED) ; "never_a_retirement")]
    #[test_case("revise", UNREAD_FILE, Some(NO_EVIDENCE) ; "not_a_file_git_does_not_track")]
    fn a_tracked_file_backs_a_revision_or_a_confirmation(
        op: &str,
        file: &str,
        dropped: Option<&str>,
    ) {
        let fixture = Fixture::new();

        let plan = fixture.plan(
            json!({"op": op, "name": KEPT, "content": REVISED_BODY, "evidence": [file]}),
            &fixture.shown(),
            &[],
        );

        let reasons: Vec<&str> = plan
            .dropped
            .iter()
            .map(|dropped| dropped.reason.as_str())
            .collect();
        assert_eq!(reasons, Vec::from_iter(dropped));
    }

    #[test]
    fn a_retire_on_a_failed_check_alone_is_refused() {
        let fixture = Fixture::new();
        let mut shown = fixture.shown();
        shown.get_mut(STALE).unwrap().failed_check = true;

        let plan = fixture.plan(json!({"op": "retire", "name": STALE}), &shown, &[]);

        assert_eq!(plan.dropped[0].reason, UNSUPPORTED);
    }

    #[test]
    fn an_operation_on_an_unresolved_note_is_refused() {
        let fixture = Fixture::new();
        let shown = fixture.shown();

        let plan = fixture.plan(
            json!({"op": "revise", "name": DUPLICATE, "content": REVISED_BODY,
                "evidence": fixture.cited}),
            &shown,
            &[DUPLICATE],
        );

        assert_eq!(plan.dropped[0].reason, UNSETTLED);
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

        let reverted = revert_op(&fixture.learning, run, 0, &fixture.store_for());

        assert_eq!(reverted.unwrap(), Reverted::Changed);
        assert_eq!(fixture.body(DUPLICATE), None);
    }

    #[test]
    fn a_retired_note_forgotten_since_stays_forgotten() {
        let fixture = Fixture::new();
        let (run, _) = fixture.dream(vec![
            json!({"op": "retire", "name": STALE, "evidence": fixture.cited}),
        ]);
        let finished = FinishedRun {
            outcome: LEARNED.to_owned(),
            model: MODEL.to_owned(),
            tokens: 0,
            summary: String::new(),
            dropped: "[]".to_owned(),
            counts: "{}".to_owned(),
            contradicted: "[]".to_owned(),
            through_ms: None,
            edits: Vec::new(),
            transcript: Some(json!([STALE_BODY]).to_string()),
        };
        fixture
            .learning
            .finish(PROJECT, OWNER, run, now_ms(), &finished)
            .unwrap();
        fixture.memory.forget(STALE).unwrap();

        assert!(fixture.learning.edits(run).unwrap().is_empty());
        assert_eq!(fixture.learning.transcript(run).unwrap(), None);

        let reverted = revert_op(&fixture.learning, run, 0, &fixture.store_for());

        assert_eq!(reverted.unwrap(), Reverted::Changed);
        assert_eq!(fixture.body(STALE), None);
        assert!(!notes_dir(&fixture).join(STALE).exists());
    }

    #[test]
    fn a_retired_note_written_and_deleted_since_stays_deleted() {
        let fixture = Fixture::new();
        let (run, _) = fixture.dream(vec![
            json!({"op": "retire", "name": STALE, "evidence": fixture.cited}),
        ]);
        fixture
            .memory
            .write(STALE, REVISED_BODY, &session_origin())
            .unwrap();
        fixture.memory.delete(STALE, &session_origin()).unwrap();

        let reverted = revert_op(&fixture.learning, run, 0, &fixture.store_for());

        assert_eq!(reverted.unwrap(), Reverted::Changed);
        assert_eq!(fixture.body(STALE), None);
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
        let plan = validate(&report, &shown, &exists, &fixture.evidence, &HashSet::new());
        let group = ChangeGroup {
            changes: plan.ops[0].changes.clone(),
            origin: EntryOrigin::Dream(1),
            provenance: Provenance::default(),
            ledger: Ledger::Silent,
            now_ms: now_ms(),
        };
        let dir = notes_dir(&fixture);
        let crashed = fixture.memory.journal().apply_group(
            fixture.memory.scope(),
            &group,
            &HashMap::new(),
            || {
                fs::write(dir.join(KEPT), format!("{MERGED_BODY}\n"))?;
                Err(io::Error::other("the process stopped mid-merge"))
            },
        );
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

    /// A silent group changing `name`, as the dream was shown it, to `body`.
    fn one_note(fixture: &Fixture, name: &str, body: BodyChange) -> ChangeGroup {
        ChangeGroup {
            changes: vec![NoteChange {
                name: name.to_owned(),
                expected: Expected {
                    body: Holds::Body(fixture.shown()[name].hash),
                    cues: None,
                },
                body,
                cues: None,
                verified: None,
            }],
            origin: EntryOrigin::Dream(1),
            provenance: Provenance::default(),
            ledger: Ledger::Silent,
            now_ms: now_ms(),
        }
    }

    fn another_process(fixture: &Fixture) -> MemoryStore {
        MemoryStore::open(
            &fixture.state,
            fixture.memory.scope().to_owned(),
            Source::Local(notes_dir(fixture)),
        )
        .unwrap()
    }

    #[test]
    fn a_retire_cut_short_then_deleted_elsewhere_stays_deleted() {
        let fixture = Fixture::new();
        let dir = notes_dir(&fixture);
        let retire = one_note(&fixture, STALE, BodyChange::Remove);
        let crashed = fixture.memory.journal().apply_group(
            fixture.memory.scope(),
            &retire,
            &HashMap::new(),
            || {
                fs::remove_file(dir.join(STALE))?;
                Err(io::Error::other(CRASHED))
            },
        );
        assert!(crashed.is_err());

        another_process(&fixture)
            .delete(STALE, &session_origin())
            .unwrap();
        another_process(&fixture).reconcile().unwrap();

        assert!(!dir.join(STALE).exists());
        assert_eq!(fixture.body(STALE), None);
    }

    #[test]
    fn a_store_that_already_looked_puts_back_another_process_s_cut_short_change() {
        let fixture = Fixture::new();
        fixture.memory.reconcile().unwrap();
        let dir = notes_dir(&fixture);
        let revise = one_note(&fixture, KEPT, BodyChange::Write(REVISED_BODY.to_owned()));
        let elsewhere = another_process(&fixture);
        let crashed =
            elsewhere
                .journal()
                .apply_group(elsewhere.scope(), &revise, &HashMap::new(), || {
                    fs::write(dir.join(KEPT), REVISED_BODY)?;
                    Err(io::Error::other(CRASHED))
                });
        assert!(crashed.is_err());

        fixture.memory.reconcile().unwrap();

        assert_eq!(fs::read_to_string(dir.join(KEPT)).unwrap(), KEPT_BODY);
        assert_eq!(fixture.body(KEPT).as_deref(), Some(KEPT_BODY));
    }

    #[derive(Clone, Copy)]
    enum Lost {
        Lease,
        Claims,
    }

    #[test_case(Lost::Lease ; "the_lease_passed_to_another_process")]
    #[test_case(Lost::Claims ; "its_claims_were_let_go")]
    fn a_run_that_lost_its_hold_changes_nothing(lost: Lost) {
        let fixture = Fixture::new();
        let run = fixture.begin();
        match lost {
            Lost::Lease => {
                let after_lease = now_ms() + LEASE_MS + 1;
                fixture
                    .learning
                    .begin(PROJECT, OTHER_OWNER, after_lease, LEASE_MS, 0, DREAM, None)
                    .unwrap()
                    .unwrap();
            }
            Lost::Claims => fixture.memory.journal().release_claims(run).unwrap(),
        }

        let counts = fixture.apply(
            vec![json!({"op": "revise", "name": KEPT,
                "content": REVISED_BODY, "evidence": fixture.cited})],
            run,
        );

        assert_eq!((counts.applied, counts.conflicted), (0, 1));
        assert_eq!(fixture.body(KEPT).as_deref(), Some(KEPT_BODY));
        assert!(fixture.learning.edits(run).unwrap().is_empty());
    }

    #[test]
    fn a_dream_marks_what_it_reread_but_not_what_changed_under_it() {
        let fixture = Fixture::new();
        let shown = fixture.shown();
        let (run, _) = fixture.dream(vec![json!({"op": "revise", "name": KEPT,
            "content": REVISED_BODY, "evidence": fixture.cited})]);
        fixture
            .memory
            .write(STALE, MERGED_BODY, &session_origin())
            .unwrap();
        let stores = HashMap::from([(Place::Project, fixture.memory.clone())]);

        mark_dreamed(&shown, &stores, run, NOW_MS);

        let dreamed: HashMap<String, Option<i64>> =
            worklist::notes(&[(Place::Project, fixture.memory.clone())])
                .unwrap()
                .into_iter()
                .map(|note| (note.entry.meta.name, note.dreamed_ms))
                .collect();
        assert_eq!(dreamed[KEPT], Some(NOW_MS));
        assert_eq!(dreamed[DUPLICATE], Some(NOW_MS));
        assert_eq!(dreamed[STALE], None);
    }

    #[derive(Clone, Copy)]
    enum Session {
        Local,
        SharedCollections,
        NoGlobalMemory,
        DocumentStore,
        DreamedToday,
        MirroredFromAHub,
        SharedFromThisHub,
    }

    #[test_case(Session::Local => vec![TARGET.to_owned()] ; "only_the_write_target")]
    #[test_case(Session::SharedCollections => Vec::<String>::new() ; "collections_in_a_shared_dir")]
    #[test_case(Session::NoGlobalMemory => Vec::<String>::new() ; "no_global_memory")]
    #[test_case(Session::DocumentStore => Vec::<String>::new() ; "a_document_store_session")]
    #[test_case(Session::DreamedToday => Vec::<String>::new() ; "a_collection_dreamed_today")]
    #[test_case(Session::MirroredFromAHub => Vec::<String>::new() ; "a_collection_mirrored_from_a_hub")]
    #[test_case(Session::SharedFromThisHub => vec![TARGET.to_owned()] ; "a_collection_this_hub_shares")]
    fn a_dream_reaches_a_collection_only_from_a_plain_local_session(
        session: Session,
    ) -> Vec<String> {
        let fixture = Fixture::new();
        let mut config = rules(&[(TARGET, PROJECT_PATTERN), (ALSO_SEEN, PROJECT_PATTERN)]);
        if let Session::SharedCollections = session {
            config.global_dir = Some(fixture.state.path().join(SHARED_DIR));
        }
        if let Session::DreamedToday = session {
            let target =
                MemoryStore::global(&fixture.state, &Collection::new(TARGET).unwrap(), None)
                    .unwrap();
            target
                .journal()
                .take_dream_day(target.scope(), NOW_MS, 0)
                .unwrap();
        }
        let journal = fixture.memory.journal();
        match session {
            Session::MirroredFromAHub => {
                journal.accept_collection(TARGET, HUB, NOW_MS).unwrap();
            }
            Session::SharedFromThisHub => {
                journal.add_sync_member(TARGET, NODE).unwrap();
            }
            _ => {}
        }
        drop(journal);
        let project = match session {
            Session::DocumentStore => {
                MemoryStore::for_documents(&Arc::new(LocalDocumentStore::local_with_legacy(
                    fixture.state.clone(),
                    Path::new(PROJECT),
                    ProjectKey::new(DOCUMENT_PROJECT).unwrap(),
                )))
                .unwrap()
            }
            _ => fixture.memory.clone(),
        };
        let no_global_memory = matches!(session, Session::NoGlobalMemory);

        let reach = reach(
            project,
            &fixture.state,
            &config,
            no_global_memory,
            Path::new(PROJECT),
            NOW_MS,
        );

        reach
            .places
            .iter()
            .filter_map(|(place, _)| match place {
                Place::Project => None,
                Place::Collection(collection) => Some(collection.to_string()),
            })
            .collect()
    }

    #[test_case(false => false ; "kept_from_the_engine_by_default")]
    #[test_case(true => true ; "read_when_global_decisions_allows")]
    fn a_collection_reaches_the_decision_engine_only_when_allowed(decisions: bool) -> bool {
        let fixture = Fixture::new();
        let mut config = rules(&[(TARGET, PROJECT_PATTERN)]);
        config.global_decisions = decisions;

        let reach = reach(
            fixture.memory.clone(),
            &fixture.state,
            &config,
            false,
            Path::new(PROJECT),
            NOW_MS,
        );

        assert!(reach.decides(&Place::Project));
        let (collection, _) = reach.places.last().unwrap();
        reach.decides(collection)
    }

    fn notes_dir(fixture: &Fixture) -> PathBuf {
        let Source::Local(dir) = fixture.memory.source() else {
            panic!("{PROJECT} keeps its notes on this machine");
        };
        dir.clone()
    }
}
