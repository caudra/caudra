//! What a dream may change about collections themselves: create one for the
//! notes it moves together, describe one better, or retire one it emptied.
//! Each change is one operation of the run, kept in its ledger under
//! [`COLLECTION_TARGET`] with the row's draft before and after, so it
//! reverts with the notes the run moved.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use caudra_config::LearningTarget;
use caudra_storage::learning::{LearningEdit, LearningStore, StoredEdit};
use caudra_storage::memory_collections::{
    Collection, CollectionDraft, CollectionMeta, CollectionPatch, CollectionStoreError, CreatedBy,
};
use caudra_storage::memory_groups::{BodyChange, RunLedger};
use caudra_storage::memory_journal::{MemoryJournal, MemoryJournalError};
use caudra_storage::project_identity::ProjectMatch;
use caudra_storage::sessions::SessionError;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use super::report::{DreamPlan, OpKind, PlannedOp};
use super::{Dreamer, Place, op_index};
use crate::learning::apply::{
    self, COLLECTION_TARGET, CollectionItem, CollectionPlan, Dropped, FEW_NOTES,
    MIN_COLLECTION_NOTES, NAME_TAKEN, REPEATED, SECRET, UNAVAILABLE, UNDESCRIBED,
};
use crate::memory::store::{
    MemoryError, MemoryStore, Source, collection_dir, local_id_of_scope, now_ms,
};
use crate::memory::sync;
use crate::permissions::review::redact_text;
use crate::projects::{BoundFolders, keeper_home};

pub const NOT_REACHED: &str = "names a collection this dream may not change";
pub const DEFAULT_KEPT: &str = "the default collection is never retired";
pub const STILL_HOLDS: &str = "the collection would still hold notes";
pub const UNCHANGED: &str = "changes nothing about the collection";
pub const UNCREATED: &str = "moves into a collection the run does not create";
/// The revision the rows give a collection they create.
const FIRST_REVISION: u64 = 1;

/// The after-state a dream records for a collection it creates: the row's
/// draft and which row the run made.
#[derive(Serialize, Deserialize)]
struct Made {
    #[serde(flatten)]
    draft: CollectionDraft,
    made: Identity,
}

/// The row a run created: its revision then, and a time no later than its
/// creation.
#[derive(Serialize, Deserialize)]
struct Identity {
    revision: u64,
    since_ms: i64,
}

/// A shared collection a dream sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub meta: CollectionMeta,
    /// When a dream took the collection before this one, if ever.
    pub last_look: Option<i64>,
    /// Mirrored from a hub, which alone changes it: a project's note may
    /// move in, and nothing else.
    pub mirrored: bool,
    /// The dream rereads it: it is not mirrored, and no dream took it
    /// within a day. Only then may notes move out, or its row change.
    pub reached: bool,
}

impl Seen {
    /// Whether an operator changed the row since a dream last took it.
    fn operator_edited(&self) -> bool {
        self.meta
            .operator_edited_ms
            .is_some_and(|edited| self.last_look.is_none_or(|look| edited > look))
    }
}

/// The collections a dream sees, and whether it may create one.
#[derive(Debug, Clone, Default)]
pub struct CollectionGround {
    pub rows: HashMap<Collection, Seen>,
    /// The dream reads shared memory, so it may create a collection.
    pub creatable: bool,
    /// The project the dream's folder belongs to, which a new collection
    /// may target instead of showing everywhere.
    pub project: Option<ProjectMatch>,
}

impl CollectionGround {
    /// Whether a move from `from` to `to` waits for the user: an operator
    /// changed either collection since a dream last took it, or the note
    /// leaves a sensitive collection for one that is not.
    pub fn held(&self, from: &Place, to: &Place) -> bool {
        let seen = |place: &Place| match place {
            Place::Collection(collection) => self.rows.get(collection),
            Place::Project => None,
        };
        let sensitive = |place| seen(place).is_some_and(|seen| seen.meta.sensitive);
        [from, to]
            .into_iter()
            .any(|place| seen(place).is_some_and(Seen::operator_edited))
            || (sensitive(from) && !sensitive(to))
    }

    /// The collection `name` and its row, when the dream may change it.
    fn reached(&self, name: &str) -> Result<(Collection, &Seen), &'static str> {
        let collection = Collection::new(name.trim()).map_err(|_| NOT_REACHED)?;
        let seen = self
            .rows
            .get(&collection)
            .filter(|seen| seen.reached)
            .ok_or(NOT_REACHED)?;
        Ok((collection, seen))
    }
}

/// What a collection operation changes in the rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionChange {
    Create(CollectionPlan),
    Edit {
        collection: Collection,
        revision: u64,
        patch: CollectionPatch,
    },
    Retire {
        collection: Collection,
        revision: u64,
    },
}

#[derive(Debug, Error)]
pub enum ChangeError {
    #[error("{0}")]
    Refused(&'static str),
    #[error(transparent)]
    Rows(#[from] CollectionStoreError),
    #[error(transparent)]
    Journal(#[from] MemoryJournalError),
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A new collection as the learner's rules allow one, never one the dream
/// sees already.
pub(super) fn check_create(
    item: &CollectionItem,
    ground: &CollectionGround,
) -> Result<PlannedOp, &'static str> {
    if !ground.creatable {
        return Err(UNAVAILABLE);
    }
    let planned = apply::new_collection(item, ground.project.as_ref())?;
    if ground.rows.contains_key(&planned.collection) {
        return Err(NAME_TAKEN);
    }
    Ok(row_op(
        OpKind::CreateCollection,
        &planned.collection,
        [None, Some(&planned.draft)],
        CollectionChange::Create(planned.clone()),
        false,
    ))
}

/// A new description, rules or sensitivity for a collection the dream
/// reached. It never clears `sensitive` nor changes whom the collection
/// shows to.
pub(super) fn check_edit(
    name: &str,
    fields: [Option<&str>; 3],
    sensitive: bool,
    ground: &CollectionGround,
) -> Result<PlannedOp, &'static str> {
    let (collection, seen) = ground.reached(name)?;
    let [description, belongs, excludes] = fields.map(|field| field.map(str::trim));
    if [description, belongs]
        .iter()
        .flatten()
        .any(|text| text.is_empty())
    {
        return Err(UNDESCRIBED);
    }
    if [description, belongs, excludes]
        .iter()
        .flatten()
        .any(|text| redact_text(text) != *text)
    {
        return Err(SECRET);
    }
    let before = seen.meta.draft();
    let patch = CollectionPatch {
        description: description.map(str::to_owned),
        belongs: belongs.map(str::to_owned),
        excludes: excludes.map(str::to_owned),
        sensitive: (sensitive && !before.sensitive).then_some(true),
        ..CollectionPatch::default()
    };
    let mut after = before.clone();
    patch.apply(&mut after);
    if after == before {
        return Err(UNCHANGED);
    }
    Ok(row_op(
        OpKind::EditCollection,
        &collection,
        [Some(&before), Some(&after)],
        CollectionChange::Edit {
            revision: seen.meta.revision,
            collection: collection.clone(),
            patch,
        },
        seen.operator_edited(),
    ))
}

/// The retirement of a collection the dream reached, never the default.
/// [`settle`] keeps it only when the run leaves the collection empty.
pub(super) fn check_retire(
    name: &str,
    ground: &CollectionGround,
) -> Result<PlannedOp, &'static str> {
    let (collection, seen) = ground.reached(name)?;
    if collection == Collection::fallback() {
        return Err(DEFAULT_KEPT);
    }
    Ok(row_op(
        OpKind::RetireCollection,
        &collection,
        [Some(&seen.meta.draft()), None],
        CollectionChange::Retire {
            revision: seen.meta.revision,
            collection: collection.clone(),
        },
        seen.operator_edited(),
    ))
}

fn row_op(
    kind: OpKind,
    collection: &Collection,
    [before, after]: [Option<&CollectionDraft>; 2],
    change: CollectionChange,
    proposal: bool,
) -> PlannedOp {
    PlannedOp {
        kind,
        place: Place::Collection(collection.clone()),
        changes: Vec::new(),
        edits: vec![LearningEdit {
            target: COLLECTION_TARGET.to_owned(),
            path: collection.scope(),
            before: before.map(draft_json),
            after: after.map(draft_json),
            evidence: draft_json(&Vec::<String>::new()),
        }],
        evidence: Vec::new(),
        proposal,
        arrival: None,
        collection: Some(change),
    }
}

fn draft_json(draft: &impl serde::Serialize) -> String {
    serde_json::to_string(draft).unwrap_or_default()
}

fn parsed(json: Option<&str>) -> Option<CollectionDraft> {
    serde_json::from_str(json?).ok()
}

/// Drops what the plan's other operations do not bear out: a new collection
/// fewer than [`MIN_COLLECTION_NOTES`] distinct notes move into at once,
/// not counting moves that wait for the user, or that another operation
/// creates too, with every move into it, and a retirement that leaves notes
/// of `exists` in its collection.
pub(super) fn settle(plan: &mut DreamPlan, exists: &HashSet<String>, ground: &CollectionGround) {
    let arrivals = |plan: &DreamPlan, collection: &Collection| {
        plan.ops
            .iter()
            .filter_map(|op| match &op.arrival {
                Some((Place::Collection(to), arrival)) if to == collection => {
                    Some((op.proposal, arrival.name.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let committed = |plan: &DreamPlan, collection: &Collection| {
        arrivals(plan, collection)
            .into_iter()
            .filter(|(proposal, _)| !proposal)
            .map(|(_, name)| name)
            .collect::<HashSet<_>>()
            .len()
    };
    let mut drops: Vec<(usize, &'static str)> = Vec::new();
    let mut created = HashSet::new();
    for (index, op) in plan.ops.iter().enumerate() {
        let Some(CollectionChange::Create(planned)) = &op.collection else {
            continue;
        };
        let reason = match () {
            _ if !created.insert(planned.collection.clone()) => Some(REPEATED),
            _ if committed(plan, &planned.collection) < MIN_COLLECTION_NOTES => Some(FEW_NOTES),
            _ => None,
        };
        if let Some(reason) = reason {
            drops.push((index, reason));
        }
    }
    let kept: HashSet<&Collection> = plan
        .ops
        .iter()
        .enumerate()
        .filter(|(index, _)| !drops.iter().any(|(dropped, _)| dropped == index))
        .filter_map(|(_, op)| match &op.collection {
            Some(CollectionChange::Create(planned)) => Some(&planned.collection),
            _ => None,
        })
        .collect();
    for (index, op) in plan.ops.iter().enumerate() {
        if let Some((Place::Collection(to), _)) = &op.arrival
            && !ground.rows.contains_key(to)
            && !kept.contains(to)
        {
            drops.push((index, UNCREATED));
        }
    }
    for (index, op) in plan.ops.iter().enumerate() {
        let Some(CollectionChange::Retire { collection, .. }) = &op.collection else {
            continue;
        };
        let place = Place::Collection(collection.clone());
        let standing = |index: &usize| !drops.iter().any(|(dropped, _)| dropped == index);
        let leaving: HashSet<String> = plan
            .ops
            .iter()
            .enumerate()
            .filter(|(at, other)| standing(at) && other.place == place)
            .flat_map(|(_, other)| &other.changes)
            .filter(|change| change.body == BodyChange::Remove)
            .map(|change| place.address(&change.name))
            .collect();
        let stays = exists
            .iter()
            .any(|address| place.name_in(address).is_some() && !leaving.contains(address));
        if stays || !arrivals(plan, collection).is_empty() {
            drops.push((index, STILL_HOLDS));
        }
    }
    drops.sort_by_key(|(index, _)| *index);
    drops.dedup_by_key(|(index, _)| *index);
    for (index, reason) in drops.into_iter().rev() {
        let op = plan.ops.remove(index);
        let dropped = match (&op.collection, &op.place) {
            (Some(_), Place::Collection(collection)) => {
                Dropped::filed(COLLECTION_TARGET, collection.as_str(), reason)
            }
            _ => Dropped::filed(
                LearningTarget::Memory.as_str(),
                op.edits.first().map_or("", |edit| edit.path.as_str()),
                reason,
            ),
        };
        plan.dropped.push(dropped);
    }
}

/// Applies collection operation `op`, the `index`th of the plan, as
/// `dreamer`'s, or records it as a proposal. A new collection is created on
/// this machine, and asked of the hub when this machine mirrors collections
/// from one, then joins `stores`; a retired one leaves them, with its
/// folder. False when the run lost its lease, or the row changed or the
/// collection left the dream's space since the dream read it.
pub(super) fn apply(
    op: &PlannedOp,
    change: &CollectionChange,
    index: usize,
    dreamer: &Dreamer<'_>,
    stores: &mut HashMap<Place, Arc<MemoryStore>>,
) -> Result<bool, ChangeError> {
    if let CollectionChange::Edit { collection, .. } | CollectionChange::Retire { collection, .. } =
        change
        && !stores.contains_key(&Place::Collection(collection.clone()))
    {
        return Ok(false);
    }
    let journal = MemoryJournal::open(dreamer.state)?;
    let now = now_ms();
    let edits = match change {
        CollectionChange::Create(planned) => op
            .edits
            .iter()
            .map(|edit| LearningEdit {
                after: Some(draft_json(&Made {
                    draft: planned.draft.clone(),
                    made: Identity {
                        revision: FIRST_REVISION,
                        since_ms: now,
                    },
                })),
                ..edit.clone()
            })
            .collect(),
        _ => op.edits.clone(),
    };
    let run = RunLedger {
        run_id: dreamer.run_id,
        owner: dreamer.owner,
        op: op_index(index),
        edits: &edits,
        now_ms: now,
    };
    if op.proposal {
        return Ok(journal.propose_edits(&run)?);
    }
    let rows = journal.collections();
    let changed = match change {
        CollectionChange::Create(planned) => {
            let request = journal.mirrors_any()?;
            let created = rows
                .create_in_run(
                    &planned.collection,
                    &planned.draft,
                    CreatedBy::Dreamer,
                    dreamer.space,
                    request,
                    &run,
                )
                .map_err(|error| match error {
                    CollectionStoreError::NameTaken(_) | CollectionStoreError::CapReached => {
                        ChangeError::Refused(apply::row_refusal(&error))
                    }
                    error => error.into(),
                })?;
            if created.is_some() {
                fs::create_dir_all(collection_dir(dreamer.state, &planned.collection))?;
                stores.insert(
                    Place::Collection(planned.collection.clone()),
                    MemoryStore::global(dreamer.state, &planned.collection)?,
                );
            }
            created.is_some()
        }
        CollectionChange::Edit {
            collection,
            revision,
            patch,
        } => unless_moved(rows.update_in_run(&collection.scope(), *revision, patch, &run))?,
        CollectionChange::Retire {
            collection,
            revision,
        } => {
            let remove = || sync::remove_folder(dreamer.state, collection);
            let retired = rows.retire_in_run(&collection.scope(), *revision, &run, remove);
            let retired = unless_moved(retired)?;
            if retired {
                stores.remove(&Place::Collection(collection.clone()));
            }
            retired
        }
    };
    if changed {
        sync::tell_changed();
    }
    Ok(changed)
}

/// Whether a row change went through, false when the row moved since the
/// dream read it or still holds notes a move of the run left.
fn unless_moved<T>(
    changed: Result<Option<T>, CollectionStoreError>,
) -> Result<bool, CollectionStoreError> {
    match changed {
        Ok(changed) => Ok(changed.is_some()),
        Err(CollectionStoreError::Stale { .. } | CollectionStoreError::HoldsNotes(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Puts back what collection edit `stored` changed, while the row still
/// holds what the run left: a collection the run created goes once it is
/// empty again, an edited one gets its words back, keeping the run's
/// sensitivity, and a retired one comes back empty in the space that keeps
/// the notes of the dream's folder `cwd`. False when the row moved, or the
/// collection the run created still holds notes, which the log says.
pub(super) fn undo(
    stored: &StoredEdit,
    cwd: &Path,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<bool, ChangeError> {
    let edit = &stored.edit;
    let collection = Collection::from_scope(&edit.path).ok_or(ChangeError::Refused(NOT_REACHED))?;
    let place = Place::Collection(collection.clone());
    let project = store_for(&Place::Project)?;
    let journal = project.journal();
    let rows = journal.collections();
    let row = rows.get(&edit.path)?;
    let (before, after) = (
        parsed(edit.before.as_deref()),
        parsed(edit.after.as_deref()),
    );
    match (before, after, row) {
        (None, Some(_), None) => Ok(true),
        (None, Some(_), Some(row)) if !made_by_run(&row, edit.after.as_deref()) => {
            warn!(%collection, run = stored.run_id, "a reverted dream leaves a collection changed or made again since");
            Ok(false)
        }
        (None, Some(_), Some(row)) => {
            let store = store_for(&place)?;
            let remove = || remove_folder(&store, &collection);
            match rows.retire(&edit.path, row.revision, remove) {
                Ok(_) => {
                    sync::tell_changed();
                    Ok(true)
                }
                Err(
                    error @ (CollectionStoreError::HoldsNotes(_)
                    | CollectionStoreError::SharedWithNodes(_)
                    | CollectionStoreError::Mirrored(_)),
                ) => {
                    warn!(%collection, run = stored.run_id, %error, "a reverted dream leaves the collection it created");
                    Ok(false)
                }
                Err(error) => Err(error.into()),
            }
        }
        (Some(before), Some(after), Some(row)) if same_words(&row.draft(), &after) => {
            rows.update(&edit.path, row.revision, &words(&before), false)?;
            Ok(true)
        }
        (Some(before), None, None) => {
            let read = || BoundFolders::read(&journal.project_registry());
            let (folders, tree) = BoundFolders::with_spaces(&journal.spaces(), read)
                .map_err(CollectionStoreError::from)?;
            let keeper =
                local_id_of_scope(project.scope()).and_then(|id| folders.keeper_at(cwd, id));
            let space = keeper_home(&tree, keeper);
            match journal.mirrors_any()? {
                true => rows.request(&collection, &before, CreatedBy::Dreamer, space)?,
                false => rows.create(&collection, &before, CreatedBy::Dreamer, space)?,
            };
            drop(journal);
            if let Source::Anchored(dir) = store_for(&place)?.source() {
                fs::create_dir_all(dir.path())?;
            }
            sync::tell_changed();
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Applies the open proposal of collection operation `op` of run `run_id`,
/// held in `stored`, while the row still says what the dream read. False
/// when it moved, or a collection to retire still holds notes.
pub(super) fn accept(
    learning: &LearningStore,
    run_id: i64,
    op: i64,
    stored: &[&StoredEdit],
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<bool, ChangeError> {
    let [stored] = stored else {
        return Ok(false);
    };
    let edit = &stored.edit;
    let Some(collection) = Collection::from_scope(&edit.path) else {
        return Ok(false);
    };
    let project = store_for(&Place::Project)?;
    let journal = project.journal();
    let rows = journal.collections();
    let (Some(row), Some(before)) = (rows.get(&edit.path)?, parsed(edit.before.as_deref())) else {
        return Ok(false);
    };
    if !same_words(&row.draft(), &before) {
        return Ok(false);
    }
    match parsed(edit.after.as_deref()) {
        Some(after) => {
            let patch = CollectionPatch {
                sensitive: (after.sensitive && !row.sensitive).then_some(true),
                ..words(&after)
            };
            rows.update(&edit.path, row.revision, &patch, false)?;
        }
        None => {
            let store = store_for(&Place::Collection(collection.clone()))?;
            let remove = || remove_folder(&store, &collection);
            if !unless_moved(rows.retire(&edit.path, row.revision, remove).map(Some))? {
                return Ok(false);
            }
        }
    }
    sync::tell_changed();
    Ok(learning.accept_with(run_id, op, |_| Ok::<_, SessionError>(true))?)
}

/// Whether `row` is the one a run's creation, whose after-state is `after`,
/// made and nobody changed since.
fn made_by_run(row: &CollectionMeta, after: Option<&str>) -> bool {
    let Some(Made { made, .. }) = after.and_then(|json| serde_json::from_str(json).ok()) else {
        return false;
    };
    row.created_by == CreatedBy::Dreamer
        && row.revision == made.revision
        && row.created_ms == made.since_ms
        && row.operator_edited_ms.is_none()
}

/// Deletes the folder of `collection`, whose store is `store`. Callers open
/// the store while the row still exists, as opening one without a row adds
/// it again.
fn remove_folder(store: &MemoryStore, collection: &Collection) -> io::Result<()> {
    match store.source() {
        Source::Anchored(dir) => sync::remove_folder_at(dir.root(), collection),
        Source::Local(_) => Ok(()),
    }
}

fn same_words(row: &CollectionDraft, draft: &CollectionDraft) -> bool {
    (&row.description, &row.belongs, &row.excludes)
        == (&draft.description, &draft.belongs, &draft.excludes)
}

/// The patch that gives a row the words of `draft`.
fn words(draft: &CollectionDraft) -> CollectionPatch {
    CollectionPatch {
        description: Some(draft.description.clone()),
        belongs: Some(draft.belongs.clone()),
        excludes: Some(draft.excludes.clone()),
        ..CollectionPatch::default()
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::StateDir;
    use caudra_storage::history_search::{HistoryRef, HistoryStream};
    use caudra_storage::id::{ItemId, SessionId, SpaceId};
    use caudra_storage::learning::DREAM;
    use caudra_storage::memory_collections::{
        DEFAULT_COLLECTION, LOCAL_COLLECTION, MAX_SHARED_COLLECTIONS,
    };
    use caudra_storage::memory_groups::{ChangeGroup, Expected, Holds, Ledger, NoteChange};
    use caudra_storage::memory_journal::{EntryOrigin, Provenance};
    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::spaces::{GENERAL, ItemKind};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::learning::apply::{
        CAP_REACHED, Evidence, NOT_VISIBLE, Reverted, RunCounts, TARGETED_WITHOUT_PROJECT,
    };
    use crate::learning::dream::report::{DreamReport, MIRRORED_TARGET, NOT_SHOWN, validate};
    use crate::learning::dream::{ShownNote, accept_op, revert_op, revert_run};
    use crate::projects;
    use crate::spaces::tests::space;

    const PROJECT: &str = "/work/project";
    const BELOW: &str = "/work/project/docs";
    const OWNER: &str = "dreamer";
    const MODEL: &str = "dreamer-model";
    const LEASE_MS: i64 = 60_000;
    const SESSION: &str = "ses_writer";
    const NOTES: [(&str, &str); 3] = [
        ("cargo.md", "# Cargo\nBuild with cargo build.\n"),
        ("clippy.md", "# Clippy\nRun clippy with warnings denied.\n"),
        ("nextest.md", "# Nextest\nRun tests with cargo nextest.\n"),
    ];
    const LOCAL: &str = LOCAL_COLLECTION;
    const WORK: &str = "work";
    const OTHER: &str = "other";
    const NEW: &str = "rust-tooling";
    const DESCRIPTION: &str = "How Rust projects are built and tested";
    const BELONGS: &str = "Cargo, clippy and nextest habits";
    const BETTER: &str = "Rust build, lint and test habits";
    const CUE: &str = "compile";
    const STRAY: &str = "stray.md";
    const STRAY_BODY: &str = "# Stray\nWritten after the dream.\n";
    const GHOST_ROW: &str =
        "a collection's store must open before its row goes, or it adds the row again";

    struct Fixture {
        _dir: TempDir,
        state: StateDir,
        cwd: &'static Path,
        memory: Arc<MemoryStore>,
        learning: LearningStore,
        evidence: Evidence,
        cited: Vec<String>,
        /// Where the dreamer works, and what its collections belong to.
        space: SpaceId,
    }

    struct Dreamt {
        run: i64,
        plan: DreamPlan,
        counts: RunCounts,
        skipped: Vec<Dropped>,
    }

    impl Fixture {
        fn new() -> Self {
            Self::at(PROJECT)
        }

        fn at(cwd: &'static str) -> Self {
            let dir = TempDir::new().unwrap();
            let state = StateDir::from_path(dir.path().to_path_buf());
            let cwd = Path::new(cwd);
            let memory = MemoryStore::for_cwd(&state, cwd).unwrap();
            for (name, body) in NOTES {
                memory
                    .write(name, body, &EntryOrigin::Session(SESSION.to_owned()))
                    .unwrap();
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
                cwd,
                memory,
                evidence: Evidence::new([reference]),
                cited,
                space: GENERAL,
            }
        }

        /// The dreamer at `cwd`, in a project that belongs to another space.
        fn elsewhere(cwd: &'static str) -> Self {
            crate::engine::run_in_process();
            let mut fixture = Self::at(cwd);
            fixture.space = space(&fixture.state, OTHER);
            let project = {
                let journal = fixture.memory.journal();
                let registry = journal.project_registry();
                let made = registry.create(OTHER, ProjectKind::Folder, LOCAL_NODE, false);
                let project = made.unwrap().id;
                let (key, spaces) = (project.to_string(), journal.spaces());
                spaces
                    .set_home(ItemKind::Project, &key, fixture.space, OWNER)
                    .unwrap();
                project
            };
            let folder = Path::new(PROJECT);
            projects::bind(&fixture.state, folder, project, DecidedBy::Operator).unwrap();
            fixture
        }

        /// Shared collection `name`, as an operator created it.
        fn collection(&self, name: &str, sensitive: bool) -> Arc<MemoryStore> {
            let collection = Collection::new(name).unwrap();
            let draft = CollectionDraft {
                description: DESCRIPTION.to_owned(),
                belongs: BELONGS.to_owned(),
                sensitive,
                everywhere: true,
                ..CollectionDraft::default()
            };
            self.memory
                .journal()
                .collections()
                .create(&collection, &draft, CreatedBy::Operator, self.space)
                .unwrap();
            fs::create_dir_all(collection_dir(&self.state, &collection)).unwrap();
            MemoryStore::global(&self.state, &collection).unwrap()
        }

        /// Lets `space` make a collection `name` and retire it again.
        fn use_up(&self, name: &str, space: SpaceId) {
            let collection = Collection::new(name).unwrap();
            let journal = self.memory.journal();
            let rows = journal.collections();
            let draft = CollectionDraft::default();
            let made = rows.create(&collection, &draft, CreatedBy::Operator, space);
            let row = made.unwrap();
            rows.retire(&row.scope, row.revision, || Ok(())).unwrap();
        }

        fn row(&self, name: &str) -> Option<CollectionMeta> {
            let scope = Collection::new(name).unwrap().scope();
            self.memory.journal().collections().get(&scope).unwrap()
        }

        fn home(&self, name: &str) -> SpaceId {
            let tree = self.memory.journal().spaces().tree().unwrap();
            tree.home(ItemKind::Memory, name)
        }

        /// What a dream sees of `collections`, each mirrored from a hub or
        /// reached, and last taken by a dream at `last_look`.
        fn ground(&self, collections: &[(&str, bool)], last_look: Option<i64>) -> CollectionGround {
            CollectionGround {
                rows: collections
                    .iter()
                    .map(|(name, mirrored)| {
                        let seen = Seen {
                            meta: self.row(name).unwrap(),
                            last_look,
                            mirrored: *mirrored,
                            reached: !mirrored,
                        };
                        (Collection::new(name).unwrap(), seen)
                    })
                    .collect(),
                creatable: true,
                project: None,
            }
        }

        fn places(&self, ground: &CollectionGround) -> Vec<(Place, Arc<MemoryStore>, bool)> {
            let shared = ground.rows.iter().map(|(collection, seen)| {
                let store = MemoryStore::global(&self.state, collection).unwrap();
                (Place::Collection(collection.clone()), store, seen.reached)
            });
            [(Place::Project, Arc::clone(&self.memory), true)]
                .into_iter()
                .chain(shared)
                .collect()
        }

        /// Validates `ops` against every note the dream reaches, and applies
        /// them as a new run's.
        fn dream(&self, ops: Vec<Value>, ground: &CollectionGround) -> Dreamt {
            let now = now_ms();
            let run = self
                .learning
                .begin(PROJECT, OWNER, now, LEASE_MS, 0, DREAM, None)
                .unwrap()
                .unwrap()
                .id;
            let places = self.places(ground);
            let mut shown = HashMap::new();
            let mut exists = HashSet::new();
            for (place, store, reached) in &places {
                let entries = store.current().unwrap();
                let names: Vec<String> = entries
                    .iter()
                    .map(|entry| entry.meta.name.clone())
                    .collect();
                exists.extend(names.iter().map(|name| place.address(name)));
                if !reached {
                    continue;
                }
                store
                    .journal()
                    .claim_notes(store.scope(), &names, run, now, now + LEASE_MS)
                    .unwrap();
                for entry in entries {
                    let mut note =
                        ShownNote::new(place.clone(), entry.meta.name, entry.body, Vec::new());
                    note.origin = entry.meta.origin;
                    shown.insert(place.address(&note.name), note);
                }
            }
            let report = DreamReport {
                ops,
                ..DreamReport::default()
            };
            let plan = validate(
                &report,
                &shown,
                &exists,
                &self.evidence,
                &HashSet::new(),
                ground,
            );
            let mut stores = places
                .into_iter()
                .map(|(place, store, _)| (place, store))
                .collect();
            let dreamer = Dreamer {
                run_id: run,
                owner: OWNER,
                model: MODEL,
                state: &self.state,
                space: self.space,
            };
            let (counts, skipped) = super::super::apply(&plan, &mut stores, &dreamer);
            Dreamt {
                run,
                plan,
                counts,
                skipped,
            }
        }

        fn store_for(&self) -> impl Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError> + '_ {
            |place| place.store(&self.state, self.cwd)
        }

        fn body(&self, store: &MemoryStore, name: &str) -> Option<String> {
            store
                .journal()
                .live(store.scope(), name)
                .unwrap()
                .map(|entry| entry.body)
        }

        fn moves(&self, to: &str, notes: usize) -> Vec<Value> {
            NOTES[..notes]
                .iter()
                .map(|(name, _)| {
                    json!({"op": "move", "name": name, "from": LOCAL, "to": to,
                        "evidence": self.cited})
                })
                .collect()
        }
    }

    fn reasons(dreamt: &Dreamt) -> Vec<&str> {
        dreamt
            .plan
            .dropped
            .iter()
            .chain(&dreamt.skipped)
            .map(|dropped| dropped.reason.as_str())
            .collect()
    }

    fn operator_patch() -> CollectionPatch {
        CollectionPatch {
            excludes: Some(BELONGS.to_owned()),
            ..CollectionPatch::default()
        }
    }

    fn create(name: &str, everywhere: bool, sensitive: bool) -> Value {
        json!({"op": "create_collection", "name": name, "description": DESCRIPTION,
            "belongs": BELONGS, "everywhere": everywhere, "sensitive": sensitive})
    }

    #[test]
    fn a_move_carries_a_note_and_its_cues_into_a_collection_and_reverts_back() {
        let fixture = Fixture::new();
        let work = fixture.collection(WORK, false);
        let (name, body) = NOTES[0];
        let cues = ChangeGroup {
            changes: vec![NoteChange {
                name: name.to_owned(),
                expected: Expected {
                    body: Holds::Any,
                    cues: None,
                },
                body: BodyChange::Keep,
                cues: Some(vec![CUE.to_owned()]),
                verified: None,
            }],
            origin: EntryOrigin::External,
            provenance: Provenance::default(),
            ledger: Ledger::Silent,
            now_ms: now_ms(),
        };
        fixture.memory.apply_group(&cues).unwrap();
        let ground = fixture.ground(&[(WORK, false)], None);

        let dreamt = fixture.dream(fixture.moves(WORK, 1), &ground);

        assert_eq!(dreamt.counts.applied, 1, "{:?}", reasons(&dreamt));
        assert_eq!(fixture.body(&fixture.memory, name), None);
        assert_eq!(fixture.body(&work, name).as_deref(), Some(body));
        assert_eq!(work.cues().unwrap()[name], [CUE]);
        let reverted = revert_op(
            &fixture.learning,
            dreamt.run,
            0,
            fixture.cwd,
            &fixture.store_for(),
        );
        assert_eq!(reverted.unwrap(), Reverted::Reverted);
        assert_eq!(fixture.body(&fixture.memory, name).as_deref(), Some(body));
        assert_eq!(fixture.body(&work, name), None);
        assert_eq!(fixture.memory.cues().unwrap()[name], [CUE]);
    }

    #[test_case(false, true, None ; "a_project_note_into_a_mirrored_collection")]
    #[test_case(true, true, Some(MIRRORED_TARGET) ; "a_collection_note_into_a_mirrored_collection")]
    #[test_case(true, false, None ; "a_collection_note_into_another")]
    fn a_mirrored_collection_takes_only_project_notes(
        from_collection: bool,
        mirrored: bool,
        dropped: Option<&str>,
    ) {
        let fixture = Fixture::new();
        let other = fixture.collection(OTHER, false);
        fixture.collection(WORK, false);
        let (name, body) = NOTES[0];
        if from_collection {
            fixture.memory.delete(name, &EntryOrigin::External).unwrap();
            other.write(name, body, &EntryOrigin::External).unwrap();
        }
        let from = if from_collection { OTHER } else { LOCAL };
        let ground = fixture.ground(&[(OTHER, false), (WORK, mirrored)], None);
        let op = json!({"op": "move", "name": name, "from": from, "to": WORK});

        let dreamt = fixture.dream(vec![op], &ground);

        assert_eq!(reasons(&dreamt), Vec::from_iter(dropped));
    }

    #[test_case(json!({"op": "move", "name": "cargo.md", "from": WORK, "to": LOCAL}), NOT_SHOWN ; "a_note_moved_out")]
    #[test_case(json!({"op": "edit_collection", "name": WORK, "description": BETTER}), NOT_REACHED ; "an_edit")]
    #[test_case(json!({"op": "retire_collection", "name": WORK}), NOT_REACHED ; "a_retirement")]
    fn a_mirrored_collection_is_changed_by_its_hub_alone(op: Value, reason: &str) {
        let fixture = Fixture::new();
        let work = fixture.collection(WORK, false);
        let (name, body) = NOTES[0];
        work.write(name, body, &EntryOrigin::Synced).unwrap();
        let ground = fixture.ground(&[(WORK, true)], None);

        let dreamt = fixture.dream(vec![op], &ground);

        assert_eq!(reasons(&dreamt), [reason]);
        assert_eq!(fixture.body(&work, name).as_deref(), Some(body));
        assert_eq!(fixture.row(WORK).unwrap().description, DESCRIPTION);
    }

    #[test_case(DEFAULT_COLLECTION, false, Some(DEFAULT_KEPT) ; "the_default_collection")]
    #[test_case(LOCAL, false, Some(NOT_REACHED) ; "local_memory")]
    #[test_case(WORK, false, Some(STILL_HOLDS) ; "a_collection_that_keeps_a_note")]
    #[test_case(WORK, true, None ; "a_collection_its_notes_left")]
    fn only_a_collection_the_run_empties_retires(name: &str, emptied: bool, dropped: Option<&str>) {
        let fixture = Fixture::new();
        fixture.collection(DEFAULT_COLLECTION, false);
        let work = fixture.collection(WORK, false);
        let (note, body) = NOTES[0];
        fixture.memory.delete(note, &EntryOrigin::External).unwrap();
        work.write(note, body, &EntryOrigin::Session(SESSION.to_owned()))
            .unwrap();
        let ground = fixture.ground(&[(DEFAULT_COLLECTION, false), (WORK, false)], None);
        let mut ops = vec![json!({"op": "retire_collection", "name": name})];
        if emptied {
            ops.push(json!({"op": "move", "name": note, "from": WORK, "to": LOCAL}));
        }

        let dreamt = fixture.dream(ops, &ground);

        assert_eq!(reasons(&dreamt), Vec::from_iter(dropped));
        let retired = dropped.is_none();
        assert_eq!(fixture.row(WORK).is_none(), retired);
        assert_eq!(
            collection_dir(&fixture.state, &Collection::new(WORK).unwrap()).exists(),
            !retired
        );
        if retired {
            assert_eq!(fixture.body(&fixture.memory, note).as_deref(), Some(body));
            assert_eq!(
                dreamt.plan.ops.last().unwrap().kind,
                OpKind::RetireCollection
            );
        }
    }

    #[test_case(3, true, None ; "three_notes_seen_everywhere")]
    #[test_case(2, true, Some(FEW_NOTES) ; "two_notes")]
    #[test_case(3, false, Some(TARGETED_WITHOUT_PROJECT) ; "targeted_without_a_project")]
    fn a_new_collection_needs_three_notes_and_shows_everywhere_without_a_project(
        notes: usize,
        everywhere: bool,
        refused: Option<&str>,
    ) {
        let fixture = Fixture::new();
        let ground = fixture.ground(&[], None);
        let mut ops = fixture.moves(NEW, notes);
        ops.push(create(NEW, everywhere, true));

        let dreamt = fixture.dream(ops, &ground);

        let row = fixture.row(NEW);
        match refused {
            None => {
                assert!(reasons(&dreamt).is_empty(), "{:?}", reasons(&dreamt));
                let row = row.unwrap();
                assert_eq!(row.created_by, CreatedBy::Dreamer);
                assert!(row.sensitive);
                assert_eq!(dreamt.plan.ops[0].kind, OpKind::CreateCollection);
                let store =
                    MemoryStore::global(&fixture.state, &Collection::new(NEW).unwrap()).unwrap();
                assert_eq!(store.current().unwrap().len(), NOTES.len());
                assert!(fixture.memory.current().unwrap().is_empty());
            }
            Some(reason) => {
                assert!(row.is_none());
                assert!(reasons(&dreamt).contains(&reason));
                assert!(reasons(&dreamt).contains(&UNCREATED));
                assert_eq!(fixture.memory.current().unwrap().len(), NOTES.len());
            }
        }
    }

    #[test]
    fn created_collection_gets_the_runs_space() {
        let fixture = Fixture::elsewhere(PROJECT);
        let mut ops = fixture.moves(NEW, NOTES.len());
        ops.push(create(NEW, true, false));

        let dreamt = fixture.dream(ops, &fixture.ground(&[], None));

        assert!(fixture.row(NEW).is_some(), "{:?}", reasons(&dreamt));
        assert_eq!(fixture.home(NEW), fixture.space);
    }

    #[test]
    fn a_collection_moved_while_the_model_ran_is_left_alone() {
        let fixture = Fixture::elsewhere(PROJECT);
        let work = fixture.collection(WORK, false);
        let ground = fixture.ground(&[(WORK, false)], None);
        let mut ops = fixture.moves(WORK, NOTES.len());
        ops.push(json!({"op": "edit_collection", "name": WORK, "description": BETTER}));
        let asked = ops.len();
        fixture
            .memory
            .journal()
            .spaces()
            .set_home(ItemKind::Memory, WORK, GENERAL, OWNER)
            .unwrap();

        let dreamt = fixture.dream(ops, &ground);

        assert_eq!(dreamt.counts.conflicted, asked, "{:?}", reasons(&dreamt));
        assert!(work.current().unwrap().is_empty());
        assert_eq!(fixture.memory.current().unwrap().len(), NOTES.len());
        assert_eq!(fixture.row(WORK).unwrap().description, DESCRIPTION);
    }

    #[test_case(PROJECT ; "in_the_projects_folder")]
    #[test_case(BELOW ; "in_a_plain_folder_below_it")]
    fn undo_restores_the_home(cwd: &'static str) {
        let fixture = Fixture::elsewhere(cwd);
        fixture.collection(WORK, false);
        let ground = fixture.ground(&[(WORK, false)], None);
        let op = json!({"op": "retire_collection", "name": WORK});
        let dreamt = fixture.dream(vec![op], &ground);
        assert!(fixture.row(WORK).is_none(), "{:?}", reasons(&dreamt));
        fixture.use_up(WORK, GENERAL);

        let reverted = revert_op(
            &fixture.learning,
            dreamt.run,
            0,
            fixture.cwd,
            &fixture.store_for(),
        );

        assert_eq!(reverted.unwrap(), Reverted::Reverted);
        assert!(fixture.row(WORK).is_some());
        assert_eq!(fixture.home(WORK), fixture.space);
    }

    #[test]
    fn moves_that_wait_for_the_user_never_count_toward_a_new_collection() {
        let fixture = Fixture::new();
        let work = fixture.collection(WORK, true);
        for (name, body) in NOTES {
            fixture.memory.delete(name, &EntryOrigin::External).unwrap();
            work.write(name, body, &EntryOrigin::Session(SESSION.to_owned()))
                .unwrap();
        }
        let ground = fixture.ground(&[(WORK, false)], None);
        let mut ops: Vec<Value> = NOTES
            .iter()
            .map(|(name, _)| {
                json!({"op": "move", "name": name, "from": WORK, "to": NEW,
                    "evidence": fixture.cited})
            })
            .collect();
        ops.push(create(NEW, true, false));

        let dreamt = fixture.dream(ops, &ground);

        assert!(
            reasons(&dreamt).contains(&FEW_NOTES),
            "{:?}",
            reasons(&dreamt)
        );
        assert!(fixture.row(NEW).is_none());
        assert_eq!(work.current().unwrap().len(), NOTES.len());
    }

    #[test_case(false, NAME_TAKEN ; "a_name_taken_meanwhile")]
    #[test_case(true, CAP_REACHED ; "the_cap_reached_meanwhile")]
    fn a_collection_the_rows_refuse_leaves_its_notes_where_they_are(fill: bool, reason: &str) {
        let fixture = Fixture::new();
        let ground = fixture.ground(&[], None);
        let mut ops = fixture.moves(NEW, NOTES.len());
        ops.push(create(NEW, true, false));
        let names: Vec<String> = match fill {
            true => (0..MAX_SHARED_COLLECTIONS)
                .map(|index| format!("{OTHER}-{index}"))
                .collect(),
            false => vec![NEW.to_owned()],
        };
        for name in &names {
            let collection = Collection::new(name).unwrap();
            let draft = CollectionDraft {
                description: DESCRIPTION.to_owned(),
                belongs: BELONGS.to_owned(),
                everywhere: true,
                ..CollectionDraft::default()
            };
            let _ = fixture.memory.journal().collections().create(
                &collection,
                &draft,
                CreatedBy::Operator,
                GENERAL,
            );
        }

        let dreamt = fixture.dream(ops, &ground);

        assert_eq!(reasons(&dreamt), [reason; NOTES.len() + 1]);
        assert_eq!(dreamt.counts.skipped, NOTES.len() + 1);
        assert_eq!(fixture.memory.current().unwrap().len(), NOTES.len());
    }

    #[test_case(true, false, true ; "sensitivity_is_set")]
    #[test_case(false, true, true ; "sensitivity_is_never_cleared")]
    fn an_edit_rewords_a_collection_and_only_ever_marks_it_sensitive(
        asked: bool,
        sensitive: bool,
        after: bool,
    ) {
        let fixture = Fixture::new();
        fixture.collection(WORK, sensitive);
        let ground = fixture.ground(&[(WORK, false)], None);
        let op = json!({"op": "edit_collection", "name": WORK, "description": BETTER,
            "sensitive": asked});

        let dreamt = fixture.dream(vec![op], &ground);

        assert_eq!(dreamt.counts.applied, 1, "{:?}", reasons(&dreamt));
        let row = fixture.row(WORK).unwrap();
        assert_eq!((row.description.as_str(), row.sensitive), (BETTER, after));
        assert_eq!(row.operator_edited_ms, None);
    }

    #[test_case(None, true ; "never_dreamed")]
    #[test_case(Some(0), true ; "edited_after_the_last_dream")]
    #[test_case(Some(i64::MAX), false ; "edited_before_the_last_dream")]
    fn a_collection_an_operator_edited_since_the_last_dream_waits_for_the_user(
        last_look: Option<i64>,
        held: bool,
    ) {
        let fixture = Fixture::new();
        fixture.collection(WORK, false);
        let row = fixture.row(WORK).unwrap();
        let patch = CollectionPatch {
            excludes: Some(BELONGS.to_owned()),
            ..CollectionPatch::default()
        };
        fixture
            .memory
            .journal()
            .collections()
            .update(&row.scope, row.revision, &patch, true)
            .unwrap();
        let ground = fixture.ground(&[(WORK, false)], last_look);
        let op = json!({"op": "edit_collection", "name": WORK, "description": BETTER});

        let dreamt = fixture.dream(vec![op], &ground);

        assert_eq!(
            (dreamt.counts.awaiting, dreamt.counts.applied),
            (usize::from(held), usize::from(!held))
        );
        let described = |fixture: &Fixture| fixture.row(WORK).unwrap().description;
        assert_eq!(described(&fixture) == BETTER, !held);
        if held {
            assert!(accept_op(&fixture.learning, dreamt.run, 0, &fixture.store_for()).unwrap());
            assert_eq!(described(&fixture), BETTER);
        }
    }

    #[test_case(false ; "an_empty_collection_goes")]
    #[test_case(true ; "a_collection_given_a_note_since_stays")]
    fn a_reverted_creation_moves_the_notes_back(given_a_note: bool) {
        let fixture = Fixture::new();
        let ground = fixture.ground(&[], None);
        let mut ops = fixture.moves(NEW, NOTES.len());
        ops.push(create(NEW, true, false));
        let dreamt = fixture.dream(ops, &ground);
        assert!(reasons(&dreamt).is_empty(), "{:?}", reasons(&dreamt));
        let collection = Collection::new(NEW).unwrap();
        if given_a_note {
            MemoryStore::global(&fixture.state, &collection)
                .unwrap()
                .write(STRAY, STRAY_BODY, &EntryOrigin::External)
                .unwrap();
        }

        let reverted = revert_run(
            &fixture.learning,
            dreamt.run,
            fixture.cwd,
            &fixture.store_for(),
        )
        .unwrap();

        let left = usize::from(given_a_note);
        assert_eq!(reverted, (NOTES.len() + 1 - left, left));
        assert_eq!(fixture.memory.current().unwrap().len(), NOTES.len());
        assert_eq!(fixture.row(NEW).is_some(), given_a_note);
        assert_eq!(
            collection_dir(&fixture.state, &collection).exists(),
            given_a_note
        );
    }

    #[test]
    fn a_reverted_creation_leaves_a_collection_an_operator_changed_since() {
        let fixture = Fixture::new();
        let ground = fixture.ground(&[], None);
        let mut ops = fixture.moves(NEW, NOTES.len());
        ops.push(create(NEW, true, false));
        let dreamt = fixture.dream(ops, &ground);
        let row = fixture.row(NEW).unwrap();
        fixture
            .memory
            .journal()
            .collections()
            .update(&row.scope, row.revision, &operator_patch(), true)
            .unwrap();

        let reverted = revert_run(
            &fixture.learning,
            dreamt.run,
            fixture.cwd,
            &fixture.store_for(),
        )
        .unwrap();

        assert_eq!(reverted, (NOTES.len(), 1));
        assert_eq!(fixture.memory.current().unwrap().len(), NOTES.len());
        assert!(fixture.row(NEW).is_some());
        assert_eq!(
            revert_op(
                &fixture.learning,
                dreamt.run,
                0,
                fixture.cwd,
                &fixture.store_for()
            )
            .unwrap(),
            Reverted::Changed
        );
    }

    #[test_case(false ; "an_undone_creation")]
    #[test_case(true ; "an_accepted_retirement")]
    fn a_collection_store_opens_only_while_its_row_stands(retire: bool) {
        let fixture = Fixture::new();
        let journal = MemoryJournal::open(&fixture.state).unwrap();
        let store_for = |place: &Place| {
            if let Place::Collection(collection) = place {
                let row = journal.collections().get(&collection.scope()).unwrap();
                assert!(row.is_some(), "{GHOST_ROW}");
            }
            place.store(&fixture.state, Path::new(PROJECT))
        };
        if retire {
            fixture.collection(WORK, false);
            let row = fixture.row(WORK).unwrap();
            fixture
                .memory
                .journal()
                .collections()
                .update(&row.scope, row.revision, &operator_patch(), true)
                .unwrap();
            let ground = fixture.ground(&[(WORK, false)], None);
            let dreamt = fixture.dream(
                vec![json!({"op": "retire_collection", "name": WORK})],
                &ground,
            );
            assert_eq!(dreamt.counts.awaiting, 1, "{:?}", reasons(&dreamt));

            assert!(accept_op(&fixture.learning, dreamt.run, 0, &store_for).unwrap());
        } else {
            let ground = fixture.ground(&[], None);
            let mut ops = fixture.moves(NEW, NOTES.len());
            ops.push(create(NEW, true, false));
            let dreamt = fixture.dream(ops, &ground);

            let reverted =
                revert_run(&fixture.learning, dreamt.run, fixture.cwd, &store_for).unwrap();
            assert_eq!(reverted, (NOTES.len() + 1, 0));
        }

        let name = if retire { WORK } else { NEW };
        assert!(fixture.row(name).is_none());
    }

    #[test]
    fn a_move_into_a_collection_the_project_does_not_see_is_refused() {
        let fixture = Fixture::new();
        let ground = fixture.ground(&[], None);

        let dreamt = fixture.dream(fixture.moves(WORK, 1), &ground);

        assert_eq!(reasons(&dreamt), [NOT_VISIBLE]);
    }
}
