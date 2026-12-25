//! Dreaming: a learning run that rereads a few notes beside the history that
//! bears on them, and revises, merges, retires, confirms, moves or gives cue
//! words to them, and creates, describes or retires the collections they
//! live in. Each operation applies whole through the memory journal as the
//! run's, and reverts whole.

pub mod anchors;
pub mod collections;
pub mod index;
pub mod placement;
pub mod prompt;
pub mod report;
pub mod worklist;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use caudra_config::LearningTarget;
use caudra_config::spaces::SpaceContext;
use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::learning::{LearningEdit, LearningStore, Proposal, StoredEdit};
use caudra_storage::memory_collections::{Collection, CollectionStoreError};
use caudra_storage::memory_groups::{
    BodyChange, ChangeGroup, Expected, Holds, Ledger, Moved, NoteChange, Verified,
};
use caudra_storage::memory_index::IndexWriter;
use caudra_storage::memory_journal::{EntryOrigin, MemoryJournal, Provenance, body_hash};
use caudra_storage::sessions::SessionError;
use caudra_storage::spaces::ItemKind;
use thiserror::Error;
use tracing::warn;

use self::collections::{ChangeError, CollectionChange, CollectionGround, Seen};
use self::index::PlannedIndex;
use self::report::{CUES_TARGET, DreamPlan, OpKind, PlannedOp, VERIFIED_TARGET};
use super::apply::{
    COLLECTION_TARGET, Dropped, GLOBAL_PATH_SEPARATOR, Reverted, RunCounts, global_note,
};
use super::skills::{self, SKILL_TARGET, SkillError};
use crate::memory::collections::Collections;
use crate::memory::store::{MemoryError, MemoryStore, journal_body, now_ms};
use crate::memory::visibility::session_resolver;

pub const MARKDOWN_SUFFIX: &str = ".md";

#[derive(Debug, Error)]
pub enum DreamError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Skill(#[from] SkillError),
    #[error(transparent)]
    Collection(Box<ChangeError>),
}

impl From<ChangeError> for DreamError {
    fn from(error: ChangeError) -> Self {
        Self::Collection(Box::new(error))
    }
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

    /// The memory this place names.
    pub fn store(&self, state: &StateDir, cwd: &Path) -> Result<Arc<MemoryStore>, MemoryError> {
        match self {
            Self::Project => MemoryStore::for_cwd(state, cwd),
            Self::Collection(collection) => MemoryStore::global(state, collection),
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

/// What a dream may reread and rewrite. Every rule global memory sets for
/// dreams is in [`reach`].
pub struct Reach {
    /// The places the dream rereads, whose notes it may change.
    pub places: Vec<(Place, Arc<MemoryStore>)>,
    /// The other collections the project sees, which notes may only move
    /// into.
    pub others: Vec<(Place, Arc<MemoryStore>)>,
    pub collections: CollectionGround,
    /// The collections as the dream's prompt lists them, empty when it
    /// reads no shared memory.
    pub catalog: String,
}

/// The places a dream reaches: the project's own memory, and, when the
/// session reads shared memory at all (`no_global_memory` is off), each
/// shared collection of `space` the project at `cwd` sees whose folder is
/// there:
/// - one mirrored from a hub only takes notes moved in from the project's
///   own memory, as the hub alone changes it otherwise,
/// - one a dream took within a day, from any project, only takes notes,
/// - and the dream rereads and may change every other one.
pub fn reach(
    project: Arc<MemoryStore>,
    state: &StateDir,
    cwd: &Path,
    space: &SpaceContext,
    no_global_memory: bool,
    now_ms: i64,
) -> Reach {
    let mut reach = Reach {
        places: vec![(Place::Project, Arc::clone(&project))],
        others: Vec::new(),
        collections: CollectionGround::default(),
        catalog: String::new(),
    };
    if no_global_memory {
        return reach;
    }
    let visible = Collections::open(state, cwd, Some(project), space).own();
    for (meta, shared) in visible.shared_rows() {
        let store = &shared.store;
        if !store.available() {
            continue;
        }
        let (mirrored, dreamed, last_look) = {
            let journal = store.journal();
            (
                journal.mirrors(shared.collection.as_str()).unwrap_or(true),
                journal
                    .dreamed_since(store.scope(), now_ms - COLLECTION_DREAM_EVERY_MS)
                    .unwrap_or(true),
                journal.dream_day(store.scope()).ok().flatten(),
            )
        };
        let reached = !mirrored && !dreamed;
        let place = (
            Place::Collection(shared.collection.clone()),
            Arc::clone(store),
        );
        match reached {
            true => reach.places.push(place),
            false => reach.others.push(place),
        }
        reach.collections.rows.insert(
            shared.collection.clone(),
            Seen {
                meta: meta.clone(),
                last_look,
                mirrored,
                reached,
            },
        );
    }
    reach.catalog = visible.placement(false);
    reach.collections.creatable = true;
    reach.collections.project = session_resolver(state).project_for(cwd, space.held().space());
    reach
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
/// under, the model that wrote the plan, the state directory its
/// collections live in, and the space those it creates belong to.
pub struct Dreamer<'a> {
    pub run_id: i64,
    pub owner: &'a str,
    pub model: &'a str,
    pub state: &'a StateDir,
    pub space: SpaceId,
}

/// The shared collections that belong to `dreamer`'s space now.
fn own_collections(dreamer: &Dreamer<'_>) -> Result<HashSet<Collection>, CollectionStoreError> {
    let journal = MemoryJournal::open(dreamer.state)?;
    let tree = journal.spaces().tree()?;
    let own =
        |collection: &Collection| tree.home(ItemKind::Memory, collection.as_str()) == dreamer.space;
    let rows = journal.collections().list_shared()?;
    Ok(rows
        .iter()
        .filter_map(|row| Collection::from_scope(&row.scope))
        .filter(own)
        .collect())
}

/// Applies each planned operation as `dreamer`'s in the stores its places
/// name, once `stores` is left with the collections its space still has. An
/// operation whose notes or collection moved since the dream read them, or
/// that the run no longer holds, is left out and counted as conflicted; one
/// that fails is left out, counted as failed, and the rest still apply. A
/// collection the rows refuse to create is skipped, with every move into
/// it, which leaves those notes where they are. Returns what was skipped.
pub fn apply(
    plan: &DreamPlan,
    stores: &mut HashMap<Place, Arc<MemoryStore>>,
    dreamer: &Dreamer<'_>,
) -> (RunCounts, Vec<Dropped>) {
    let mut counts = RunCounts {
        proposed: plan.proposed,
        ..RunCounts::default()
    };
    let mut skipped = Vec::new();
    let mut refused: HashMap<&Collection, &'static str> = HashMap::new();
    let run = dreamer.run_id;
    let own = own_collections(dreamer).unwrap_or_else(|error| {
        warn!(run, %error, "memory collections unreadable, so the dream changes none");
        HashSet::new()
    });
    stores.retain(|place, _| match place {
        Place::Project => true,
        Place::Collection(collection) => own.contains(collection),
    });
    for (index, op) in plan.ops.iter().enumerate() {
        if let Some((to @ Place::Collection(collection), arrival)) = &op.arrival
            && let Some(reason) = refused.get(collection)
        {
            counts.skipped += 1;
            skipped.push(Dropped::filed(
                LearningTarget::Memory.as_str(),
                &to.address(&arrival.name),
                reason,
            ));
            continue;
        }
        let applied = match &op.collection {
            Some(change) => collections::apply(op, change, index, dreamer, stores),
            None => apply_op(stores, op, index, dreamer).map_err(ChangeError::from),
        };
        match applied {
            Ok(true) if op.proposal => counts.awaiting += 1,
            Ok(true) => counts.applied += 1,
            Ok(false) => counts.conflicted += 1,
            Err(ChangeError::Refused(reason)) => {
                counts.skipped += 1;
                if let Some(CollectionChange::Create(planned)) = &op.collection {
                    refused.insert(&planned.collection, reason);
                    skipped.push(Dropped::filed(
                        COLLECTION_TARGET,
                        planned.collection.as_str(),
                        reason,
                    ));
                }
            }
            Err(error) => {
                warn!(run, op = index, kind = ?op.kind, %error, "dream operation failed to apply");
                counts.failed += 1;
            }
        }
    }
    (counts, skipped)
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

/// Applies note operation `op`, the `index`th of the plan: a move as one
/// group in each of its two places, which apply together and keep the note's
/// lineage, every other operation as one group in its place.
pub(crate) fn apply_op(
    stores: &HashMap<Place, Arc<MemoryStore>>,
    op: &PlannedOp,
    index: usize,
    dreamer: &Dreamer<'_>,
) -> Result<bool, MemoryError> {
    let Some(store) = stores.get(&op.place) else {
        return Ok(false);
    };
    let now = now_ms();
    let group = |changes: Vec<NoteChange>, edits: Vec<LearningEdit>| ChangeGroup {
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
    let Some((to, arrival)) = &op.arrival else {
        let (changes, edits) = match op.kind {
            OpKind::Confirm => verify(store, op, now)?,
            _ => (op.changes.clone(), op.edits.clone()),
        };
        let group = group(changes, edits);
        return Ok(match op.proposal {
            true => store.journal().propose(store.scope(), &group)?,
            false => store.apply_group(&group)?.is_some(),
        });
    };
    let Some(target) = stores.get(to) else {
        return Ok(false);
    };
    let (left, arrived): (Vec<LearningEdit>, Vec<LearningEdit>) = op
        .edits
        .iter()
        .cloned()
        .partition(|edit| Place::locate(&edit.path).0 == op.place);
    let left = group(op.changes.clone(), left);
    let arrived = group(vec![arrival.clone()], arrived);
    Ok(match op.proposal {
        true => store
            .journal()
            .propose_groups(&[(store.scope(), &left), (target.scope(), &arrived)])?,
        false => {
            let moved = Moved {
                from: store.scope().to_owned(),
                to: target.scope().to_owned(),
                name: arrival.name.clone(),
            };
            MemoryStore::apply_together(&[(store, &left), (target, &arrived)], &[moved])?.is_some()
        }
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
/// run left. `cwd` is the folder the run belongs to, and `store_for` opens the
/// memory a place names.
pub fn revert_op(
    learning: &LearningStore,
    run_id: i64,
    op: i64,
    cwd: &Path,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<Reverted, DreamError> {
    revert_op_edits(
        learning,
        run_id,
        op,
        &learning.edits(run_id)?,
        cwd,
        store_for,
    )
}

pub fn revert_op_edits(
    learning: &LearningStore,
    run_id: i64,
    op: i64,
    edits: &[StoredEdit],
    cwd: &Path,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<Reverted, DreamError> {
    if !valid_review(learning, run_id, edits)? {
        return Ok(Reverted::Changed);
    }
    let skill = edits
        .iter()
        .find(|edit| edit.op == Some(op) && edit.standing() && edit.edit.target == SKILL_TARGET);
    if let Some(skill) = skill {
        let reverted = skills::revert(&skill.edit).map_err(SkillError::from)?;
        if reverted == Reverted::Reverted {
            learning.mark_reverted(run_id, skill.seq, now_ms())?;
        }
        return Ok(reverted);
    }
    Ok(
        match revert(learning, run_id, edits, Some(op), cwd, store_for)? {
            (reverted, 0) if reverted > 0 => Reverted::Reverted,
            _ => Reverted::Changed,
        },
    )
}

/// Undoes every operation of run `run_id` not yet undone: the notes all
/// together or, when any note one changed moved since, nothing, then each
/// collection change that still holds what the run left, and drops the
/// index rows it wrote, which then count as one operation. Returns how many
/// operations were reverted and how many were left as they are.
pub fn revert_run(
    learning: &LearningStore,
    run_id: i64,
    cwd: &Path,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<(usize, usize), DreamError> {
    revert_run_edits(learning, run_id, &learning.edits(run_id)?, cwd, store_for)
}

pub fn revert_run_edits(
    learning: &LearningStore,
    run_id: i64,
    edits: &[StoredEdit],
    cwd: &Path,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<(usize, usize), DreamError> {
    if !valid_review(learning, run_id, edits)? {
        return Ok((0, 1));
    }
    let (reverted, left) = revert(learning, run_id, edits, None, cwd, store_for)?;
    if learning.placement_context(run_id)?.is_some() {
        return Ok((reverted, left));
    }
    if reverted == 0 && left > 0 {
        return Ok((0, left));
    }
    let project = store_for(&Place::Project)?;
    let index = project
        .journal()
        .drop_run_index(project.scope(), run_id)
        .map_err(MemoryError::from)?;
    Ok((reverted + usize::from(index > 0), left))
}

/// Undoes the standing edits of operation `op` of run `run_id`, or of every
/// operation: the notes as one step across the places they changed,
/// journaled as the run's undoing, then each collection change. Returns how
/// many operations were undone and how many were left as they are.
fn revert(
    learning: &LearningStore,
    run_id: i64,
    edits: &[StoredEdit],
    op: Option<i64>,
    cwd: &Path,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<(usize, usize), DreamError> {
    let all: Vec<&StoredEdit> = edits
        .iter()
        .filter(|edit| {
            edit.standing()
                && edit.op.is_some()
                && edit.edit.target != SKILL_TARGET
                && op.is_none_or(|op| edit.op == Some(op))
        })
        .collect();
    let ops = |edits: &[&StoredEdit]| {
        edits
            .iter()
            .filter_map(|edit| edit.op)
            .collect::<BTreeSet<_>>()
            .len()
    };
    let (rows, notes): (Vec<&StoredEdit>, Vec<&StoredEdit>) = all
        .iter()
        .copied()
        .partition(|edit| edit.edit.target == COLLECTION_TARGET);
    let at_ms = now_ms();
    if !notes.is_empty() {
        let stores = stores_for(&notes, store_for)?;
        let mut parts = Vec::new();
        for (place, edits) in by_place(&notes) {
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
            parts.push((&stores[&place], group));
        }
        let parts: Vec<(&MemoryStore, &ChangeGroup)> = parts
            .iter()
            .map(|(store, group)| (store.as_ref(), group))
            .collect();
        let moves: Vec<Moved> = lineage(&notes, &stores)
            .into_iter()
            .map(|moved| Moved {
                from: moved.to,
                to: moved.from,
                name: moved.name,
            })
            .collect();
        if MemoryStore::apply_together(&parts, &moves)?.is_none() {
            return Ok((0, ops(&all)));
        }
    }
    let mut left = Vec::new();
    for stored in rows.iter().rev() {
        match collections::undo(stored, cwd, store_for)? {
            true => {
                learning.mark_reverted(stored.run_id, stored.seq, at_ms)?;
            }
            false => left.push(*stored),
        }
    }
    if !left.is_empty() {
        let collections: Vec<&str> = left
            .iter()
            .map(|stored| stored.edit.path.as_str())
            .collect();
        warn!(
            run = run_id,
            ?collections,
            "dream collection changes left as they are"
        );
    }
    Ok((ops(&all) - ops(&left), ops(&left)))
}

/// `edits` by the place each changes a note in.
fn by_place<'a>(edits: &[&'a StoredEdit]) -> HashMap<Place, Vec<&'a StoredEdit>> {
    let mut places: HashMap<Place, Vec<&StoredEdit>> = HashMap::new();
    for edit in edits {
        places
            .entry(Place::locate(&edit.edit.path).0)
            .or_default()
            .push(edit);
    }
    places
}

/// The store of each place `edits` change a note in.
fn stores_for(
    edits: &[&StoredEdit],
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<HashMap<Place, Arc<MemoryStore>>, MemoryError> {
    by_place(edits)
        .into_keys()
        .map(|place| Ok((place.clone(), store_for(&place)?)))
        .collect()
}

/// The notes `edits` move: each removed from one place by an operation that
/// writes it new in another, by the scopes of `stores`.
fn lineage(edits: &[&StoredEdit], stores: &HashMap<Place, Arc<MemoryStore>>) -> Vec<Moved> {
    let scope = |place: &Place| stores.get(place).map(|store| store.scope().to_owned());
    edits
        .iter()
        .filter(|left| left.edit.before.is_some() && left.edit.after.is_none())
        .flat_map(|left| {
            let (from, name) = Place::locate(&left.edit.path);
            edits
                .iter()
                .filter(move |arrived| {
                    arrived.op == left.op
                        && arrived.edit.before.is_none()
                        && arrived.edit.after.is_some()
                })
                .filter_map(move |arrived| {
                    let (to, arrived_name) = Place::locate(&arrived.edit.path);
                    if arrived_name != name || to == from {
                        return None;
                    }
                    Some(Moved {
                        from: scope(&from)?,
                        to: scope(&to)?,
                        name: name.to_owned(),
                    })
                })
        })
        .collect()
}

/// Applies the open proposal of operation `op` of run `run_id`, provided every
/// note it changes still holds what the dream read, the collection row it
/// changes still says what the dream read, or the skill file a draft writes
/// still holds what the draft was made from. False when one moved, or the
/// proposal is no longer open.
pub fn accept_op(
    learning: &LearningStore,
    run_id: i64,
    op: i64,
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<bool, DreamError> {
    accept_op_edits(learning, run_id, op, &learning.edits(run_id)?, store_for)
}

fn valid_review(
    learning: &LearningStore,
    run: i64,
    edits: &[StoredEdit],
) -> Result<bool, SessionError> {
    let placement = learning.placement_context(run)?.is_some();
    Ok(edits.iter().all(|e| {
        e.run_id == run
            && (!placement || (e.op.is_some() && e.edit.target == LearningTarget::Memory.as_str()))
    }))
}

pub fn accept_op_edits(
    learning: &LearningStore,
    run_id: i64,
    op: i64,
    edits: &[StoredEdit],
    store_for: &dyn Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError>,
) -> Result<bool, DreamError> {
    if !valid_review(learning, run_id, edits)? {
        return Ok(false);
    }
    let edits: Vec<&StoredEdit> = edits
        .iter()
        .filter(|edit| edit.op == Some(op) && edit.proposal == Some(Proposal::Open))
        .collect();
    if edits.iter().any(|edit| edit.edit.target == SKILL_TARGET) {
        return Ok(skills::accept(learning, run_id, op)?);
    }
    let (rows, notes): (Vec<&StoredEdit>, Vec<&StoredEdit>) = edits
        .into_iter()
        .partition(|edit| edit.edit.target == COLLECTION_TARGET);
    if !rows.is_empty() {
        return Ok(collections::accept(learning, run_id, op, &rows, store_for)?);
    }
    if notes.is_empty() {
        return Ok(false);
    }
    let evidence: Vec<String> = notes
        .iter()
        .flat_map(|edit| {
            serde_json::from_str::<Vec<String>>(&edit.edit.evidence).unwrap_or_default()
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let stores = stores_for(&notes, store_for)?;
    let at_ms = now_ms();
    let groups: Vec<(Place, ChangeGroup)> = by_place(&notes)
        .into_iter()
        .map(|(place, edits)| {
            let group = ChangeGroup {
                changes: edits.iter().map(|edit| redo(edit)).collect(),
                origin: EntryOrigin::Dream(run_id),
                provenance: Provenance {
                    model: None,
                    evidence: evidence.clone(),
                },
                ledger: Ledger::Accepted {
                    edits: edits.iter().map(|edit| (edit.run_id, edit.seq)).collect(),
                },
                now_ms: at_ms,
            };
            (place, group)
        })
        .collect();
    let parts: Vec<(&MemoryStore, &ChangeGroup)> = groups
        .iter()
        .map(|(place, group)| (stores[place].as_ref(), group))
        .collect();
    Ok(MemoryStore::apply_together(&parts, &lineage(&notes, &stores))?.is_some())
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
    use caudra_storage::memory_collections::DEFAULT_COLLECTION;
    use caudra_storage::memory_index::IndexRow;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{Access, GENERAL, ItemKind};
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
    use crate::memory::store::Source;
    use crate::spaces::tests::space;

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
    const TARGET: &str = DEFAULT_COLLECTION;
    const HUB: &str = "hub-a";
    const NODE: &str = "node-a";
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
            validate(
                &report,
                shown,
                &exists,
                &self.evidence,
                &files,
                &CollectionGround::default(),
            )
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
                &CollectionGround::default(),
            );
            assert!(plan.dropped.is_empty(), "{:?}", plan.dropped);
            let mut stores = HashMap::from([(Place::Project, self.memory.clone())]);
            apply(&plan, &mut stores, &self.dreamer(run)).0
        }

        fn dreamer(&self, run_id: i64) -> Dreamer<'_> {
            Dreamer {
                run_id,
                owner: OWNER,
                model: MODEL,
                state: &self.state,
                space: GENERAL,
            }
        }

        fn store_for(&self) -> impl Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError> + '_ {
            |place| place.store(&self.state, Path::new(PROJECT))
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
            Path::new(PROJECT),
            &fixture.store_for(),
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
        let mut stores = HashMap::from([(Place::Project, fixture.memory.clone())]);
        let dreamer = fixture.dreamer(run);
        let current = || -> Vec<bool> {
            let index = fixture.memory.journal().index(fixture.memory.scope());
            index.unwrap().iter().map(|stored| stored.current).collect()
        };

        let (mut counts, _) = apply(&plan, &mut stores, &dreamer);
        let moved = apply_index(plan.index.as_ref().unwrap(), &stores, &dreamer, &mut counts);

        assert!(moved.is_empty());
        assert_eq!((counts.applied, counts.indexed), (1, 1));
        assert_eq!(current(), [true]);
        assert_eq!(
            revert_run(
                &fixture.learning,
                run,
                Path::new(PROJECT),
                &fixture.store_for()
            )
            .unwrap(),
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

        let reverted = revert_run(
            &fixture.learning,
            run,
            Path::new(PROJECT),
            &fixture.store_for(),
        );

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

        revert_run(
            &fixture.learning,
            run,
            Path::new(PROJECT),
            &fixture.store_for(),
        )
        .unwrap();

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

        let reverted = revert_run(
            &fixture.learning,
            run,
            Path::new(PROJECT),
            &fixture.store_for(),
        );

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
            revert_op(
                &fixture.learning,
                run,
                0,
                Path::new(PROJECT),
                &fixture.store_for()
            )
            .unwrap(),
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
            revert_run(
                &fixture.learning,
                run,
                Path::new(PROJECT),
                &fixture.store_for()
            )
            .unwrap(),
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

        let reverted = revert_op(
            &fixture.learning,
            run,
            0,
            Path::new(PROJECT),
            &fixture.store_for(),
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

        let reverted = revert_op(
            &fixture.learning,
            run,
            0,
            Path::new(PROJECT),
            &fixture.store_for(),
        );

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

        let reverted = revert_op(
            &fixture.learning,
            run,
            0,
            Path::new(PROJECT),
            &fixture.store_for(),
        );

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
        let plan = validate(
            &report,
            &shown,
            &exists,
            &fixture.evidence,
            &HashSet::new(),
            &CollectionGround::default(),
        );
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
        NoGlobalMemory,
        DreamedToday,
        MirroredFromAHub,
        SharedFromThisHub,
        InABorrowingSpace,
    }

    #[test_case(Session::Local => vec![TARGET.to_owned()] ; "only_the_write_target")]
    #[test_case(Session::NoGlobalMemory => Vec::<String>::new() ; "no_global_memory")]
    #[test_case(Session::DreamedToday => Vec::<String>::new() ; "a_collection_dreamed_today")]
    #[test_case(Session::MirroredFromAHub => Vec::<String>::new() ; "a_collection_mirrored_from_a_hub")]
    #[test_case(Session::SharedFromThisHub => vec![TARGET.to_owned()] ; "a_collection_this_hub_shares")]
    #[test_case(Session::InABorrowingSpace => Vec::<String>::new() ; "a_collection_another_space_shares")]
    fn a_dream_reaches_a_collection_only_from_a_plain_local_session(
        session: Session,
    ) -> Vec<String> {
        let fixture = Fixture::new();
        if let Session::DreamedToday = session {
            let target =
                MemoryStore::global(&fixture.state, &Collection::new(TARGET).unwrap()).unwrap();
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
        let project = fixture.memory.clone();
        let no_global_memory = matches!(session, Session::NoGlobalMemory);
        let space = if let Session::InABorrowingSpace = session {
            let borrower = space(&fixture.state, OTHER_OWNER);
            SessionDatabase::open_state(&fixture.state)
                .unwrap()
                .spaces()
                .share(ItemKind::Memory, TARGET, borrower, Some(Access::Use), OWNER)
                .unwrap();
            SpaceContext::enter(&fixture.state, None, borrower).unwrap()
        } else {
            SpaceContext::detached()
        };

        let reach = reach(
            project,
            &fixture.state,
            Path::new(PROJECT),
            &space,
            no_global_memory,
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

    fn notes_dir(fixture: &Fixture) -> PathBuf {
        fixture.memory.source().dir()
    }
}
