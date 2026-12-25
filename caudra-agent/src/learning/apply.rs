//! What Caudra does with a learner's report: checks every item against the
//! rules a model cannot be trusted to keep, applies what passes, and records
//! each change so it can be reverted. The model never writes a file.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock};

use caudra_config::LearningTarget;
use caudra_storage::StateDir;
use caudra_storage::history_search::HistoryRef;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::learning::LearningEdit;
use caudra_storage::memory_collections::{
    Collection, CollectionDraft, CollectionStoreError, CreatedBy, GLOBAL_DIR, LOCAL_COLLECTION,
};
use caudra_storage::memory_groups::{BodyChange, ChangeGroup, Expected, Holds, Ledger, NoteChange};
use caudra_storage::memory_journal::{EntryOrigin, Provenance};
use caudra_storage::project_identity::{ProjectMatch, Target};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tracing::warn;

use super::dream::Place;
use super::problem;
use super::skills::{self, SKILL_TARGET, SkillItem, SkillRemoval};
use super::targets::{
    BLOCK_CLOSE, BLOCK_OPEN, InstructionFile, MAX_BULLET_BYTES, MAX_BULLETS, Written, bullets,
    ensure_ignored,
};
use crate::memory::collections::SharedStore;
use crate::memory::store::{MemoryError, MemoryStore, journal_body, note_name, now_ms};
use crate::memory::sync::{self, SyncError};
use crate::permissions::review::redact_text;

pub const MAX_NOTE_BYTES: usize = 4 * 1024;
/// Distinct sessions a new bullet of the shared, committed file must cite.
pub const PROJECT_SESSIONS: usize = 2;
pub const EMPTY: &str = "empty";
pub const MULTI_LINE: &str = "a bullet is one line";
pub const TOO_LONG: &str = "too long";
pub const SECRET: &str = "holds text that looks secret";
pub const MARKER: &str = "holds a block marker";
pub const NO_EVIDENCE: &str = "cites no history of this project";
pub const ONE_SESSION: &str = "a shared rule needs evidence from two sessions";
pub const OVER_CAP: &str = "over the bullet cap";
pub const UNAVAILABLE: &str = "target not enabled here";
pub const CONFLICT: &str = "the file changed while the run was learning";
pub const BAD_NAME: &str = "not a valid note name";
pub const DUPLICATE: &str = "repeats another bullet";
pub const UNKNOWN_NOTE: &str = "names a memory note that does not exist";
pub const SHARED_EXISTS: &str = "would rewrite a shared note the learner cannot read";
pub const NOT_VISIBLE: &str = "names a collection this project does not see";
pub const FEW_NOTES: &str = "a new collection needs at least 3 notes from the same run";
pub const UNDESCRIBED: &str = "a new collection needs a description and what belongs in it";
pub const TARGETED_WITHOUT_PROJECT: &str =
    "a new collection must be seen everywhere while this folder belongs to no project";
pub const NAME_TAKEN: &str = "a collection of that name exists";
pub const CAP_REACHED: &str = "the shared collection cap is reached";
pub const NOT_CREATED: &str = "the collection could not be created";
pub const REPEATED: &str = "names a collection another item creates";
pub const LOCAL_TAKEN: &str = "its collection was not created, and a local note has its name";
pub const KEPT_PRIVATE: &str =
    "its sensitive collection was not created, and it never goes to less private memory";
/// Notes one run must write into a collection it creates.
pub const MIN_COLLECTION_NOTES: usize = 3;
/// What an item that creates a collection is filed under.
pub const COLLECTION_TARGET: &str = "collection";
const COMMENT_OPEN: &str = "<!--";
/// Joins `global`, a collection and a note name into a learned note's path.
pub(crate) const GLOBAL_PATH_SEPARATOR: char = '/';

/// The shape a learner reports in, given to it as its `output_schema`.
pub static OUTPUT_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    let evidence = json!({"type": "array", "items": {"type": "string"}});
    let block = json!({
        "type": ["object", "null"],
        "properties": {
            "bullets": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {"text": {"type": "string"}, "evidence": evidence},
                    "required": ["text"],
                },
            },
        },
        "required": ["bullets"],
    });
    json!({
        "type": "object",
        "properties": {
            "memory": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "content": {"type": "string"},
                        "evidence": evidence,
                        "collection": {"type": "string"},
                    },
                    "required": ["name", "content", "evidence"],
                },
            },
            "collections": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "description": {"type": "string"},
                        "belongs": {"type": "string"},
                        "excludes": {"type": "string"},
                        "sensitive": {"type": "boolean"},
                        "everywhere": {"type": "boolean"},
                    },
                    "required": ["name", "description", "belongs"],
                },
            },
            "instructions": {
                "type": "object",
                "properties": {"project": block, "local": block, "global": block},
            },
            "contradicted": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "evidence": evidence,
                        "reason": {"type": "string"},
                    },
                    "required": ["name", "evidence", "reason"],
                },
            },
            "skills": skills::schema(),
            "skill_removals": skills::removal_schema(),
            "summary": {"type": "string"},
            "reviewed_through": {"type": "string"},
        },
        "required": ["summary"],
    })
});

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Report {
    #[serde(default)]
    pub memory: Vec<NoteItem>,
    /// Shared collections to create for notes of this run.
    #[serde(default)]
    pub collections: Vec<CollectionItem>,
    #[serde(default)]
    pub instructions: Blocks,
    /// Memory notes later history contradicts, for dreaming to settle.
    #[serde(default)]
    pub contradicted: Vec<Contradiction>,
    /// Procedures to propose as skills.
    #[serde(default)]
    pub skills: Vec<SkillItem>,
    /// Skills earlier drafts wrote to propose removing.
    #[serde(default)]
    pub skill_removals: Vec<SkillRemoval>,
    #[serde(default)]
    pub summary: String,
    /// The last digest item a learner stopped at its budget reviewed.
    #[serde(default)]
    pub reviewed_through: Option<String>,
}

/// A memory note later history contradicts, and the history that does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contradiction {
    pub name: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NoteItem {
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    /// `local`, a shared collection the project sees, or one an item of
    /// the same report creates.
    #[serde(default = "local_collection")]
    pub collection: String,
}

/// A shared collection to create, for notes of the same report.
#[derive(Debug, Clone, Deserialize)]
pub struct CollectionItem {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub belongs: String,
    #[serde(default)]
    pub excludes: String,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default = "seen_everywhere")]
    pub everywhere: bool,
}

fn local_collection() -> String {
    LOCAL_COLLECTION.to_owned()
}

fn seen_everywhere() -> bool {
    true
}

/// The shared collections a run may write notes to, and where it runs.
pub struct SharedGround {
    pub state: StateDir,
    /// The shared collections the project sees.
    pub stores: Vec<SharedStore>,
    /// The names of each one's live notes.
    pub names: HashMap<Collection, HashSet<String>>,
    /// The project the run's folder belongs to, which a new collection may
    /// target instead of showing everywhere.
    pub project: Option<ProjectMatch>,
    /// The run's space, where a collection it creates belongs.
    pub space: SpaceId,
}

/// `None` leaves a target's block as it is.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Blocks {
    pub project: Option<Block>,
    pub local: Option<Block>,
    pub global: Option<Block>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Block {
    #[serde(default)]
    pub bullets: Vec<Bullet>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Bullet {
    pub text: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

impl Report {
    /// Every reference the report cites, for [`Evidence`] to resolve.
    pub fn cited(&self) -> HashSet<String> {
        let notes = self.memory.iter().flat_map(|note| &note.evidence);
        let bullets = self
            .blocks()
            .flat_map(|(_, block)| &block.bullets)
            .flat_map(|bullet| &bullet.evidence);
        let contradicted = self.contradicted.iter().flat_map(|note| &note.evidence);
        let skills = self.skills.iter().flat_map(|skill| &skill.evidence);
        let removals = self
            .skill_removals
            .iter()
            .flat_map(|removal| &removal.evidence);
        notes
            .chain(bullets)
            .chain(contradicted)
            .chain(skills)
            .chain(removals)
            .cloned()
            .collect()
    }

    fn blocks(&self) -> impl Iterator<Item = (LearningTarget, &Block)> {
        let Blocks {
            project,
            local,
            global,
        } = &self.instructions;
        [
            (LearningTarget::Project, project),
            (LearningTarget::Local, local),
            (LearningTarget::Global, global),
        ]
        .into_iter()
        .filter_map(|(target, block)| Some((target, block.as_ref()?)))
    }
}

/// The cited references that resolve in this project's history, each to its
/// session.
#[derive(Debug, Clone, Default)]
pub struct Evidence(HashMap<String, SessionId>);

impl Evidence {
    pub fn new(resolved: impl IntoIterator<Item = HistoryRef>) -> Self {
        Self(
            resolved
                .into_iter()
                .map(|reference| (reference.to_string(), reference.session))
                .collect(),
        )
    }

    /// The distinct sessions `cited` reaches, and the references that did.
    pub(crate) fn sessions(&self, cited: &[String]) -> (usize, Vec<String>) {
        let resolved: Vec<&String> = cited.iter().filter(|r| self.0.contains_key(*r)).collect();
        let sessions: HashSet<&SessionId> =
            resolved.iter().filter_map(|r| self.0.get(*r)).collect();
        (sessions.len(), resolved.into_iter().cloned().collect())
    }
}

/// An item Caudra refused, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dropped {
    pub target: String,
    pub item: String,
    pub reason: String,
}

impl Dropped {
    fn new(target: LearningTarget, item: &str, reason: &str) -> Self {
        Self::filed(target.as_str(), item, reason)
    }

    pub(crate) fn filed(target: &str, item: &str, reason: &str) -> Self {
        Self {
            target: target.to_owned(),
            item: item.to_owned(),
            reason: reason.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotePlan {
    pub name: String,
    pub content: String,
    pub evidence: Vec<String>,
    /// The shared collection it goes to, `None` for the project's own.
    pub collection: Option<Collection>,
}

/// A shared collection to create before the notes that go to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionPlan {
    pub collection: Collection,
    pub draft: CollectionDraft,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockPlan {
    pub target: LearningTarget,
    pub bullets: Vec<String>,
    pub evidence: Vec<String>,
    /// Bullets the block did not hold before.
    pub added: usize,
}

/// What passed validation, and what did not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub notes: Vec<NotePlan>,
    pub collections: Vec<CollectionPlan>,
    pub blocks: Vec<BlockPlan>,
    pub contradicted: Vec<Contradiction>,
    pub dropped: Vec<Dropped>,
    /// Notes and bullets the report proposed, not counting bullets it kept.
    pub proposed: usize,
}

/// What became of the items one run proposed, for `/learn` to show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunCounts {
    pub proposed: usize,
    pub applied: usize,
    /// Notes the run wrote as they already were.
    pub identical: usize,
    /// Bullets left out because their file changed during the run.
    pub conflicted: usize,
    /// Digest items the pre-screen judged routine and left out.
    pub skipped: usize,
    /// Operations that failed to apply, each left out whole.
    pub failed: usize,
    /// Operations proposed for the user to accept, because they change
    /// notes a person wrote.
    pub awaiting: usize,
    /// Rows of the topic index a dream wrote.
    pub indexed: usize,
}

impl RunCounts {
    pub fn json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// Checks the report against the files the learner was shown, the targets
/// enabled here, the names of the live memory notes, `None` when memory is
/// not a target, and the shared collections the project sees, `None` when
/// the learner may not write to any. A note in a shared collection only
/// adds: the learner cannot read the collection's notes, so it never
/// rewrites one. A new collection needs [`MIN_COLLECTION_NOTES`] notes of
/// the report, a description and what belongs in it, and shows everywhere
/// unless the folder belongs to a project. When it fails, its notes go to
/// the project's own memory, or are dropped when it was to be sensitive. An
/// invalid item is dropped and the rest stand.
pub fn validate(
    report: &Report,
    files: &[InstructionFile],
    notes: Option<&HashSet<String>>,
    shared: Option<&SharedGround>,
    evidence: &Evidence,
) -> Plan {
    let mut plan = Plan::default();
    for (target, block) in report.blocks() {
        let Some(file) = files.iter().find(|file| file.target == target) else {
            plan.proposed += block.bullets.len();
            plan.dropped.extend(
                block
                    .bullets
                    .iter()
                    .map(|bullet| Dropped::new(target, &bullet.text, UNAVAILABLE)),
            );
            continue;
        };
        let existing = file.bullets();
        plan.proposed += block
            .bullets
            .iter()
            .filter(|bullet| !existing.iter().any(|old| old == bullet_text(&bullet.text)))
            .count();
        plan.blocks.push(validate_block(
            target,
            block,
            &existing,
            evidence,
            &mut plan.dropped,
        ));
    }
    let mut created: Vec<(String, Result<CollectionPlan, &'static str>)> = Vec::new();
    for item in &report.collections {
        plan.proposed += 1;
        let name = item.name.trim().to_owned();
        let checked = match created.iter().any(|(other, _)| *other == name) {
            true => Err(REPEATED),
            false => check_collection(item, shared),
        };
        created.push((name, checked));
    }
    let mut passed: Vec<(NotePlan, Option<&str>)> = Vec::new();
    for note in &report.memory {
        plan.proposed += 1;
        let wanted = note.collection.trim();
        let new = (wanted != LOCAL_COLLECTION && created.iter().any(|(name, _)| name == wanted))
            .then_some(wanted);
        let target = match new {
            Some(_) => Ok(None),
            None => destination(wanted, notes, shared),
        };
        let content = note.content.trim();
        let reason = match (target.clone(), note_name(&note.name)) {
            (Err(reason), _) => Some(reason),
            (_, Err(_)) => Some(BAD_NAME),
            // A project note named like a shared one would be reverted there.
            (Ok(None), Ok(name)) => global_note(&name).map(|_| BAD_NAME),
            (Ok(Some(collection)), Ok(name)) => shared
                .and_then(|shared| shared.names.get(&collection))
                .is_some_and(|existing| existing.contains(&name))
                .then_some(SHARED_EXISTS),
        }
        .or(match () {
            _ if content.is_empty() => Some(EMPTY),
            _ if content.len() > MAX_NOTE_BYTES => Some(TOO_LONG),
            _ if redact_text(content) != content => Some(SECRET),
            _ => problem::check(content).err(),
        });
        let (sessions, cited) = evidence.sessions(&note.evidence);
        match (reason.or((sessions == 0).then_some(NO_EVIDENCE)), target) {
            (Some(reason), _) | (None, Err(reason)) => {
                plan.dropped
                    .push(Dropped::new(LearningTarget::Memory, &note.name, reason))
            }
            (None, Ok(collection)) => passed.push((
                NotePlan {
                    name: note.name.clone(),
                    content: format!("{content}\n"),
                    evidence: cited,
                    collection,
                },
                new,
            )),
        }
    }
    for (name, checked) in &mut created {
        let notes_in: HashSet<String> = passed
            .iter()
            .filter(|(_, new)| *new == Some(name.as_str()))
            .filter_map(|(note, _)| note_name(&note.name).ok())
            .collect();
        if checked.is_ok() && notes_in.len() < MIN_COLLECTION_NOTES {
            *checked = Err(FEW_NOTES);
        }
    }
    let sensitive: HashSet<&str> = report
        .collections
        .iter()
        .filter(|item| item.sensitive)
        .map(|item| item.name.trim())
        .collect();
    for (mut note, new) in passed {
        let Some(new) = new else {
            plan.notes.push(note);
            continue;
        };
        let Some((_, checked)) = created.iter().find(|(name, _)| name == new) else {
            continue;
        };
        match checked {
            Ok(planned) => note.collection = Some(planned.collection.clone()),
            Err(_) if sensitive.contains(new) => {
                plan.dropped.push(Dropped::new(
                    LearningTarget::Memory,
                    &note.name,
                    KEPT_PRIVATE,
                ));
                continue;
            }
            Err(reason) => match notes {
                None => {
                    plan.dropped
                        .push(Dropped::new(LearningTarget::Memory, &note.name, reason));
                    continue;
                }
                Some(local) if note_name(&note.name).is_ok_and(|name| local.contains(&name)) => {
                    plan.dropped.push(Dropped::new(
                        LearningTarget::Memory,
                        &note.name,
                        LOCAL_TAKEN,
                    ));
                    continue;
                }
                Some(_) => {}
            },
        }
        plan.notes.push(note);
    }
    for (name, checked) in created {
        match checked {
            Ok(planned) => plan.collections.push(planned),
            Err(reason) => plan
                .dropped
                .push(Dropped::filed(COLLECTION_TARGET, &name, reason)),
        }
    }
    for note in &report.contradicted {
        let (sessions, cited) = evidence.sessions(&note.evidence);
        let reason = match (notes, note_name(&note.name)) {
            (None, _) => Some(UNAVAILABLE),
            (_, Err(_)) => Some(BAD_NAME),
            (Some(notes), Ok(name)) if !notes.contains(&name) => Some(UNKNOWN_NOTE),
            _ if sessions == 0 => Some(NO_EVIDENCE),
            _ => None,
        };
        match reason {
            Some(reason) => {
                plan.dropped
                    .push(Dropped::new(LearningTarget::Memory, &note.name, reason))
            }
            None => plan.contradicted.push(Contradiction {
                name: note.name.clone(),
                evidence: cited,
                reason: redact_text(note.reason.trim()),
            }),
        }
    }
    plan
}

/// The shared collection a note naming `wanted` goes to, `None` for the
/// project's own memory.
fn destination(
    wanted: &str,
    notes: Option<&HashSet<String>>,
    shared: Option<&SharedGround>,
) -> Result<Option<Collection>, &'static str> {
    if wanted.is_empty() || wanted == LOCAL_COLLECTION {
        return notes.map(|_| None).ok_or(UNAVAILABLE);
    }
    let shared = shared.ok_or(UNAVAILABLE)?;
    Collection::new(wanted)
        .ok()
        .filter(|collection| shared.names.contains_key(collection))
        .map(Some)
        .ok_or(NOT_VISIBLE)
}

/// The collection `item` creates beside the shared ones the run sees, or
/// why it may not.
fn check_collection(
    item: &CollectionItem,
    shared: Option<&SharedGround>,
) -> Result<CollectionPlan, &'static str> {
    let shared = shared.ok_or(UNAVAILABLE)?;
    let planned = new_collection(item, shared.project.as_ref())?;
    match shared.names.contains_key(&planned.collection) {
        true => Err(NAME_TAKEN),
        false => Ok(planned),
    }
}

/// The collection `item` creates, or why it may not: a valid new name, a
/// description and what belongs in it, nothing secret, and seen everywhere
/// unless the folder belongs to `project`, which it then targets.
pub(crate) fn new_collection(
    item: &CollectionItem,
    project: Option<&ProjectMatch>,
) -> Result<CollectionPlan, &'static str> {
    let collection = Collection::new(item.name.trim()).map_err(|_| BAD_NAME)?;
    if collection == Collection::fallback() {
        return Err(NAME_TAKEN);
    }
    let [description, belongs, excludes] =
        [&item.description, &item.belongs, &item.excludes].map(|text| text.trim());
    if description.is_empty() || belongs.is_empty() {
        return Err(UNDESCRIBED);
    }
    if [description, belongs, excludes]
        .iter()
        .any(|text| redact_text(text) != *text)
    {
        return Err(SECRET);
    }
    let targets = match (item.everywhere, project) {
        (true, _) => Vec::new(),
        (false, None) => return Err(TARGETED_WITHOUT_PROJECT),
        (false, Some(at)) => vec![Target {
            project: at.project,
            subpath: None,
        }],
    };
    Ok(CollectionPlan {
        collection,
        draft: CollectionDraft {
            description: description.to_owned(),
            belongs: belongs.to_owned(),
            excludes: excludes.to_owned(),
            sensitive: item.sensitive,
            everywhere: item.everywhere,
            targets,
        },
    })
}

fn validate_block(
    target: LearningTarget,
    block: &Block,
    existing: &[String],
    evidence: &Evidence,
    dropped: &mut Vec<Dropped>,
) -> BlockPlan {
    let mut plan = BlockPlan {
        target,
        bullets: Vec::new(),
        evidence: Vec::new(),
        added: 0,
    };
    for bullet in &block.bullets {
        let text = bullet_text(&bullet.text);
        let kept = existing.iter().any(|old| old == text);
        let (sessions, cited) = evidence.sessions(&bullet.evidence);
        let needed = match target {
            LearningTarget::Project => PROJECT_SESSIONS,
            _ => 1,
        };
        let reason = match () {
            _ if text.is_empty() => Some(EMPTY),
            _ if text.contains(['\n', '\r']) => Some(MULTI_LINE),
            _ if text.len() > MAX_BULLET_BYTES => Some(TOO_LONG),
            _ if [BLOCK_OPEN, BLOCK_CLOSE, COMMENT_OPEN]
                .iter()
                .any(|marker| text.contains(marker)) =>
            {
                Some(MARKER)
            }
            _ if redact_text(text) != text => Some(SECRET),
            _ if plan.bullets.iter().any(|other| other == text) => Some(DUPLICATE),
            _ if kept => None,
            _ if sessions == 0 => Some(NO_EVIDENCE),
            _ if sessions < needed => Some(ONE_SESSION),
            _ => None,
        };
        let reason = reason.or((plan.bullets.len() >= MAX_BULLETS).then_some(OVER_CAP));
        match reason {
            Some(reason) => dropped.push(Dropped::new(target, text, reason)),
            None => {
                plan.added += usize::from(!kept);
                plan.bullets.push(text.to_owned());
                plan.evidence.extend(cited);
            }
        }
    }
    plan
}

fn bullet_text(text: &str) -> &str {
    text.trim().trim_start_matches("- ").trim()
}

#[derive(Debug, Error)]
pub enum ApplyError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Storage(#[from] caudra_storage::StorageError),
    #[error("a learned edit names an unknown target `{0}`")]
    Target(String),
}

/// What applying a plan changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub edits: Vec<LearningEdit>,
    /// Targets left alone because they changed while the run was learning.
    pub conflicts: Vec<LearningTarget>,
    pub counts: RunCounts,
    /// Collections that could not be created, and notes that then had
    /// nowhere to go.
    pub dropped: Vec<Dropped>,
}

impl Applied {
    pub fn count(&self, target: LearningTarget) -> usize {
        self.edits
            .iter()
            .filter(|edit| edit.target == target.as_str())
            .count()
    }
}

/// Applies the plan: each block through a compare-and-write against the file
/// the learner was shown, each new collection as the learner's, then each
/// note through the journal as `run`'s, written by `model` and citing its
/// evidence, a shared one into its collection's while no note there has its
/// name. A note whose collection could not be created goes to the project's
/// own memory instead, unless a note there has its name or the collection
/// was to be sensitive. The local file is kept out of version control
/// before anything is written to it.
pub fn apply(
    plan: &Plan,
    files: &[InstructionFile],
    memory: Option<&MemoryStore>,
    shared: Option<&SharedGround>,
    run: i64,
    model: &str,
) -> Result<Applied, ApplyError> {
    let mut applied = Applied::default();
    applied.counts.proposed = plan.proposed;
    for block in &plan.blocks {
        let Some(file) = files.iter().find(|file| file.target == block.target) else {
            continue;
        };
        if file.bullets() == block.bullets {
            continue;
        }
        let after = file.rewritten(&block.bullets);
        if block.target == LearningTarget::Local {
            ensure_ignored(&file.path)?;
        }
        match file.write_if_unchanged(&after)? {
            Written::Conflict => {
                applied.conflicts.push(block.target);
                applied.counts.conflicted += block.added;
            }
            Written::Wrote => {
                applied.counts.applied += block.added;
                applied.edits.push(LearningEdit {
                    target: block.target.as_str().to_owned(),
                    path: file.path.display().to_string(),
                    before: file.content.clone(),
                    after: Some(after),
                    evidence: evidence_json(&block.evidence),
                });
            }
        }
    }
    let mut created: HashMap<&Collection, Arc<MemoryStore>> = HashMap::new();
    let mut refused: HashMap<&Collection, (&str, bool)> = HashMap::new();
    for planned in &plan.collections {
        let Some(shared) = shared else {
            continue;
        };
        match create(shared, planned) {
            Ok(store) => {
                applied.counts.applied += 1;
                created.insert(&planned.collection, store);
            }
            Err(reason) => {
                applied.dropped.push(Dropped::filed(
                    COLLECTION_TARGET,
                    planned.collection.as_str(),
                    reason,
                ));
                refused.insert(&planned.collection, (reason, planned.draft.sensitive));
            }
        }
    }
    for note in &plan.notes {
        let name = note_name(&note.name)?;
        let refused_by = note
            .collection
            .as_ref()
            .and_then(|collection| refused.get(collection));
        if let Some((reason, sensitive)) = refused_by {
            let homeless = match memory {
                _ if *sensitive => Some(KEPT_PRIVATE),
                None => Some(*reason),
                Some(memory) => note_body(memory, &name)?.map(|_| LOCAL_TAKEN),
            };
            if let Some(reason) = homeless {
                warn!(note = %note.name, reason, "learned note dropped");
                applied
                    .dropped
                    .push(Dropped::new(LearningTarget::Memory, &note.name, reason));
                continue;
            }
        }
        let collection = note.collection.as_ref().filter(|_| refused_by.is_none());
        let (memory, path) = match (collection, memory) {
            (None, Some(memory)) => (memory, name.clone()),
            (Some(collection), _) => {
                let store = created.get(collection).or_else(|| {
                    shared?
                        .stores
                        .iter()
                        .find(|shared| shared.collection == *collection)
                        .map(|shared| &shared.store)
                });
                let Some(store) = store else {
                    continue;
                };
                (
                    &**store,
                    format!("{}{GLOBAL_PATH_SEPARATOR}{name}", collection.scope()),
                )
            }
            (None, None) => continue,
        };
        let provenance = Provenance {
            model: (!model.is_empty()).then(|| model.to_owned()),
            evidence: note.evidence.clone(),
        };
        let origin = EntryOrigin::Learner(run);
        let (before, wrote) = match collection {
            Some(_) => {
                if !add_note(memory, &name, &note.content, origin, provenance)? {
                    warn!(note = %path, "a shared note appeared before the learner wrote it");
                    applied.counts.conflicted += 1;
                    applied.dropped.push(Dropped::new(
                        LearningTarget::Memory,
                        &note.name,
                        SHARED_EXISTS,
                    ));
                    continue;
                }
                (None, true)
            }
            None => {
                let before = note_body(memory, &note.name)?;
                let wrote = memory
                    .write_with(&note.name, &note.content, &origin, provenance)?
                    .is_some();
                (before, wrote)
            }
        };
        if !wrote {
            applied.counts.identical += 1;
        } else {
            applied.counts.applied += 1;
            applied.edits.push(LearningEdit {
                target: LearningTarget::Memory.as_str().to_owned(),
                path,
                before,
                after: Some(note.content.clone()),
                evidence: evidence_json(&note.evidence),
            });
        }
    }
    Ok(applied)
}

/// Writes `content` as note `name` of `store` only while no note has that
/// name, as a shared note the learner cannot read is never rewritten. False,
/// and nothing written, when one appeared since the run looked.
fn add_note(
    store: &MemoryStore,
    name: &str,
    content: &str,
    origin: EntryOrigin,
    provenance: Provenance,
) -> Result<bool, MemoryError> {
    let group = ChangeGroup {
        changes: vec![NoteChange {
            name: name.to_owned(),
            expected: Expected {
                body: Holds::Absent,
                cues: None,
            },
            body: BodyChange::Write(content.to_owned()),
            cues: None,
            verified: None,
        }],
        origin,
        provenance,
        ledger: Ledger::Silent,
        now_ms: now_ms(),
    };
    Ok(store.apply_group(&group)?.is_some())
}

/// Creates the collection `planned` names as the learner's, and opens it.
fn create(
    shared: &SharedGround,
    planned: &CollectionPlan,
) -> Result<Arc<MemoryStore>, &'static str> {
    sync::create_collection(
        &shared.state,
        &planned.collection,
        &planned.draft,
        CreatedBy::Learner,
        shared.space,
    )
    .and_then(|_| Ok(MemoryStore::global(&shared.state, &planned.collection)?))
    .map_err(|error| {
        let reason = refusal(&error);
        warn!(collection = %planned.collection, %error, reason, "learned collection not created");
        reason
    })
}

/// Why creating a collection failed, as a dropped item records it.
pub(crate) fn refusal(error: &SyncError) -> &'static str {
    match error {
        SyncError::Collections(error) => row_refusal(error),
        _ => NOT_CREATED,
    }
}

/// Why the collection rows refused to create a collection.
pub(crate) fn row_refusal(error: &CollectionStoreError) -> &'static str {
    match error {
        CollectionStoreError::NameTaken(_) => NAME_TAKEN,
        CollectionStoreError::CapReached => CAP_REACHED,
        _ => NOT_CREATED,
    }
}

/// How a revert went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reverted {
    Reverted,
    /// The file or note changed since the run wrote it, and was left alone.
    Changed,
}

/// The collection and note name a learned note's path holds as
/// `global/<collection>/<name>`, `None` for a project note.
pub fn global_note(path: &str) -> Option<(Collection, &str)> {
    let rest = path
        .strip_prefix(GLOBAL_DIR)?
        .strip_prefix(GLOBAL_PATH_SEPARATOR)?;
    let (collection, name) = rest.split_once(GLOBAL_PATH_SEPARATOR)?;
    Some((Collection::new(collection).ok()?, name))
}

/// The memory holding the note a learned edit's `path` names: a global
/// collection's, or the project's at `cwd`.
pub fn note_store(
    path: &str,
    state: &StateDir,
    cwd: &Path,
) -> Result<Arc<MemoryStore>, MemoryError> {
    Place::locate(path).0.store(state, cwd)
}

/// Undoes one edit, provided what it wrote is still there: a block gets its
/// old bullets back, a note or an accepted skill draft its old text, and a
/// note or skill the run created goes.
/// A note's edit needs `memory` to be the store [`note_store`] names.
pub fn revert(
    edit: &LearningEdit,
    memory: Option<&MemoryStore>,
    origin: &EntryOrigin,
) -> Result<Reverted, ApplyError> {
    if edit.target == SKILL_TARGET {
        return Ok(skills::revert(edit)?);
    }
    let target = LearningTarget::ALL
        .into_iter()
        .find(|target| target.as_str() == edit.target)
        .ok_or_else(|| ApplyError::Target(edit.target.clone()))?;
    if target == LearningTarget::Memory {
        let Some(memory) = memory else {
            return Ok(Reverted::Changed);
        };
        let name = global_note(&edit.path).map_or(edit.path.as_str(), |(_, name)| name);
        let current = note_body(memory, name)?;
        let written = edit.after.as_deref().map(journal_body);
        if current.as_deref().map(journal_body) != written {
            return Ok(Reverted::Changed);
        }
        match &edit.before {
            Some(before) => memory.write(name, before, origin)?,
            None => memory.delete(name, origin)?,
        };
        return Ok(Reverted::Reverted);
    }
    let file = InstructionFile::read(target, edit.path.clone().into())
        .map_err(caudra_storage::StorageError::from)?;
    let written = edit.after.as_deref().map(bullets).unwrap_or_default();
    if file.bullets() != written {
        return Ok(Reverted::Changed);
    }
    let before = edit.before.as_deref().map(bullets).unwrap_or_default();
    Ok(match file.write_if_unchanged(&file.rewritten(&before))? {
        Written::Wrote => Reverted::Reverted,
        Written::Conflict => Reverted::Changed,
    })
}

/// The names of `memory`'s live notes.
pub fn note_names(memory: &MemoryStore) -> Result<HashSet<String>, MemoryError> {
    Ok(memory
        .journal()
        .current(memory.scope())?
        .into_iter()
        .map(|entry| entry.meta.name)
        .collect())
}

fn note_body(memory: &MemoryStore, name: &str) -> Result<Option<String>, MemoryError> {
    let name = note_name(name)?;
    let current = memory.journal().current(memory.scope())?;
    Ok(current
        .into_iter()
        .find(|entry| entry.meta.name == name)
        .map(|entry| entry.body))
}

fn evidence_json(evidence: &[String]) -> String {
    serde_json::to_string(evidence).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateClass;
    use caudra_storage::history_search::HistoryStream;
    use caudra_storage::id::ItemId;
    use caudra_storage::memory_collections::{DEFAULT_COLLECTION, MAX_SHARED_COLLECTIONS};
    use caudra_storage::memory_journal::MemoryJournal;
    use caudra_storage::project_identity::{ProjectId, Subpath};
    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{GENERAL, ItemKind};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::learning::targets::target_path;
    use crate::memory::store::collection_dir;
    use crate::memory::visibility;
    use crate::projects;
    use crate::spaces::tests::space;

    const RULE: &str = "Run cargo nextest, never cargo test";
    const OTHER_RULE: &str = "Regenerate docs with make gen-docs";
    const SECRET_RULE: &str = "Use OPENAI_API_KEY=sk-live-0123456789abcdefghijklmnop";
    const NOTE: &str = "testing.md";
    const NOTE_BODY: &str = "# Testing\n\nnextest is the runner.";
    const HAND_WRITTEN: &str = "# Project\n";
    const GITIGNORE: &str = ".gitignore";
    const IGNORE_LINE: &str = "AGENTS.local.md\n";
    const OTHER_NOTE: &str = "build.md";
    const UNSUPPORTED_NOTE: &str = "guess.md";
    const CONTRADICTION: &str = "the team moved to make test";
    const COLLECTION: &str = "work";
    const UNSEEN_COLLECTION: &str = "elsewhere";
    const NEW_COLLECTION: &str = "rust-tooling";
    const COLLECTION_DESCRIPTION: &str = "How Rust projects are built and tested";
    const COLLECTION_BELONGS: &str = "Cargo, clippy and nextest habits";
    const NEW_NOTES: [&str; 3] = ["cargo.md", "clippy.md", "nextest.md"];
    const FILLER_PREFIX: &str = "filler-";
    const GLOBAL_SCOPE: &str = "global/work";
    const GLOBAL_LOOKALIKE: &str = "global/work/testing.md";
    const PROJECT: &str = "/work/project";
    const HERE: &str = "billing";
    const ELSEWHERE: &str = "payroll";
    const MODEL: &str = "anthropic/claude-learner";
    const PROBLEM: &str = "# Problem: the proxy test hangs\nCurrent recommendation: unset NO_PROXY.\nHypothesis: NO_PROXY is read once.\n\n## Attempts\n- 2026-11-01 · ses_a/main/itm_1 · set NO_PROXY · cached · passes · hangs · CI";
    const BROKEN_PROBLEM: &str = "# Problem: the proxy test hangs\nNobody knows why.";

    fn reference(session: SessionId) -> HistoryRef {
        HistoryRef {
            session,
            stream: HistoryStream::Main,
            item: ItemId::generate(),
        }
    }

    /// Two references from one session and one from another.
    fn evidence() -> (Evidence, Vec<String>) {
        let first = SessionId::generate();
        let refs = [
            reference(first),
            reference(first),
            reference(SessionId::generate()),
        ];
        let texts = refs.iter().map(ToString::to_string).collect();
        (Evidence::new(refs), texts)
    }

    fn file(dir: &TempDir, target: LearningTarget, content: Option<&str>) -> InstructionFile {
        let path = dir.path().join(target.as_str());
        if let Some(content) = content {
            fs::write(&path, content).unwrap();
        }
        InstructionFile::read(target, path).unwrap()
    }

    fn block_report(target: LearningTarget, text: &str, cited: Vec<String>) -> Report {
        let block = Some(Block {
            bullets: vec![Bullet {
                text: text.to_owned(),
                evidence: cited,
            }],
        });
        let mut report = Report::default();
        match target {
            LearningTarget::Project => report.instructions.project = block,
            LearningTarget::Local => report.instructions.local = block,
            _ => report.instructions.global = block,
        }
        report
    }

    #[test_case(LearningTarget::Project, false ; "the_shared_file_wants_two_sessions")]
    #[test_case(LearningTarget::Local, true ; "the_local_file_takes_one")]
    #[test_case(LearningTarget::Global, true ; "the_global_file_takes_one")]
    fn one_session_of_evidence(target: LearningTarget, accepted: bool) {
        let dir = TempDir::new().unwrap();
        let (evidence, refs) = evidence();
        let report = block_report(target, RULE, refs[..2].to_vec());

        let plan = validate(
            &report,
            &[file(&dir, target, None)],
            Some(&HashSet::new()),
            None,
            &evidence,
        );

        assert_eq!(plan.blocks[0].bullets.len(), usize::from(accepted));
        if !accepted {
            assert_eq!(plan.dropped[0].reason, ONE_SESSION);
        }
    }

    #[test_case(RULE, vec![], NO_EVIDENCE ; "no_evidence")]
    #[test_case(SECRET_RULE, vec![0, 2], SECRET ; "a_secret")]
    #[test_case("two\nlines", vec![0, 2], MULTI_LINE ; "two_lines")]
    #[test_case("<!-- /caudra:learned -->", vec![0, 2], MARKER ; "a_marker")]
    fn a_bad_bullet_is_dropped(text: &str, cited: Vec<usize>, reason: &str) {
        let dir = TempDir::new().unwrap();
        let (evidence, refs) = evidence();
        let cited = cited.into_iter().map(|index| refs[index].clone()).collect();
        let report = block_report(LearningTarget::Project, text, cited);
        let files = [file(&dir, LearningTarget::Project, None)];

        let plan = validate(&report, &files, Some(&HashSet::new()), None, &evidence);

        assert!(plan.blocks[0].bullets.is_empty());
        assert_eq!(plan.dropped[0].reason, reason);
    }

    #[test_case(PROBLEM => Vec::<String>::new() ; "a_whole_record_is_kept")]
    #[test_case(BROKEN_PROBLEM => vec![problem::MALFORMED_PROBLEM.to_owned()] ; "a_broken_record_is_dropped")]
    fn a_problem_record_keeps_its_shape(content: &str) -> Vec<String> {
        let (evidence, refs) = evidence();
        let report = Report {
            memory: vec![NoteItem {
                content: content.to_owned(),
                ..note(NOTE, refs)
            }],
            ..Report::default()
        };

        let plan = validate(&report, &[], Some(&HashSet::new()), None, &evidence);

        assert_eq!(plan.notes.len(), usize::from(plan.dropped.is_empty()));
        plan.dropped
            .into_iter()
            .map(|dropped| dropped.reason)
            .collect()
    }

    #[test]
    fn a_kept_bullet_needs_no_evidence() {
        let dir = TempDir::new().unwrap();
        let existing = file(&dir, LearningTarget::Project, None).rewritten(&[RULE.to_owned()]);
        let files = [file(&dir, LearningTarget::Project, Some(&existing))];
        let report = block_report(LearningTarget::Project, RULE, Vec::new());

        let plan = validate(
            &report,
            &files,
            Some(&HashSet::new()),
            None,
            &Evidence::default(),
        );

        assert_eq!(plan.blocks[0].bullets, vec![RULE.to_owned()]);
    }

    #[test]
    fn a_conflict_skips_only_its_target() {
        let dir = TempDir::new().unwrap();
        let (evidence, refs) = evidence();
        let files = [
            file(&dir, LearningTarget::Project, Some(HAND_WRITTEN)),
            file(&dir, LearningTarget::Local, None),
        ];
        let mut report = block_report(LearningTarget::Project, RULE, refs.clone());
        report.instructions.local = block_report(LearningTarget::Local, OTHER_RULE, refs)
            .instructions
            .local;
        let plan = validate(&report, &files, Some(&HashSet::new()), None, &evidence);
        fs::write(&files[0].path, OTHER_RULE).unwrap();

        let applied = apply(&plan, &files, None, None, 1, MODEL).unwrap();

        assert_eq!(applied.conflicts, vec![LearningTarget::Project]);
        assert_eq!(applied.counts.conflicted, 1);
        assert_eq!(applied.count(LearningTarget::Local), 1);
        assert_eq!(fs::read_to_string(&files[0].path).unwrap(), OTHER_RULE);
    }

    fn named(dir: &TempDir, target: LearningTarget) -> InstructionFile {
        let path = target_path(target, dir.path(), None).unwrap();
        InstructionFile::read(target, path).unwrap()
    }

    #[test_case(LearningTarget::Local, Some(IGNORE_LINE) ; "a_local_write_ignores_the_file_first")]
    #[test_case(LearningTarget::Project, None ; "a_project_write_leaves_gitignore_alone")]
    fn writing_a_block_to_a_new_file(target: LearningTarget, gitignore: Option<&str>) {
        let dir = TempDir::new().unwrap();
        let (evidence, refs) = evidence();
        let files = [named(&dir, target)];
        let plan = validate(
            &block_report(target, RULE, refs),
            &files,
            Some(&HashSet::new()),
            None,
            &evidence,
        );

        let applied = apply(&plan, &files, None, None, 1, MODEL).unwrap();

        assert_eq!(applied.count(target), 1);
        assert_eq!(
            fs::read_to_string(dir.path().join(GITIGNORE))
                .ok()
                .as_deref(),
            gitignore
        );
    }

    #[test]
    fn nothing_to_write_creates_no_file() {
        let dir = TempDir::new().unwrap();
        let files = [
            named(&dir, LearningTarget::Project),
            named(&dir, LearningTarget::Local),
        ];
        let mut report = Report::default();
        report.instructions.project = Some(Block::default());
        report.instructions.local = Some(Block::default());
        let plan = validate(
            &report,
            &files,
            Some(&HashSet::new()),
            None,
            &Evidence::default(),
        );

        let applied = apply(&plan, &files, None, None, 1, MODEL).unwrap();

        assert!(applied.edits.is_empty());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_block_edit_reverts_while_it_is_unchanged() {
        let dir = TempDir::new().unwrap();
        let (evidence, refs) = evidence();
        let files = [file(&dir, LearningTarget::Local, Some(HAND_WRITTEN))];
        let plan = validate(
            &block_report(LearningTarget::Local, RULE, refs),
            &files,
            Some(&HashSet::new()),
            None,
            &evidence,
        );
        let applied = apply(&plan, &files, None, None, 1, MODEL).unwrap();
        let origin = EntryOrigin::External;

        let reverted = revert(&applied.edits[0], None, &origin).unwrap();

        assert_eq!(reverted, Reverted::Reverted);
        assert!(bullets(&fs::read_to_string(&files[0].path).unwrap()).is_empty());
        assert_eq!(
            revert(&applied.edits[0], None, &origin).unwrap(),
            Reverted::Changed
        );
    }

    #[test]
    fn a_note_is_written_as_the_runs_and_reverted_away() {
        let dir = TempDir::new().unwrap();
        let state = caudra_storage::StateDir::from_path(dir.path().to_path_buf());
        let memory = MemoryStore::for_cwd(&state, &PathBuf::from("/work/project")).unwrap();
        let (evidence, refs) = evidence();
        let report = Report {
            memory: vec![NoteItem {
                name: NOTE.to_owned(),
                content: NOTE_BODY.to_owned(),
                evidence: refs,
                collection: LOCAL_COLLECTION.to_owned(),
            }],
            ..Report::default()
        };
        let plan = validate(&report, &[], Some(&HashSet::new()), None, &evidence);

        let applied = apply(&plan, &[], Some(&memory), None, 7, MODEL).unwrap();

        let entries = memory.journal().current(memory.scope()).unwrap();
        assert_eq!(entries[0].meta.origin, EntryOrigin::Learner(7));
        assert_eq!(
            entries[0].meta.provenance,
            Provenance {
                model: Some(MODEL.to_owned()),
                evidence: plan.notes[0].evidence.clone(),
            }
        );
        assert!(!plan.notes[0].evidence.is_empty());
        let reverted = revert(&applied.edits[0], Some(&memory), &EntryOrigin::External);
        assert_eq!(reverted.unwrap(), Reverted::Reverted);
        assert!(note_body(&memory, NOTE).unwrap().is_none());
    }

    fn ground(
        state: &StateDir,
        collections: &[(&str, &[&str])],
        project: Option<ProjectMatch>,
    ) -> SharedGround {
        let mut stores = Vec::new();
        let mut names = HashMap::new();
        for (name, notes) in collections {
            let collection = Collection::new(name).unwrap();
            stores.push(SharedStore {
                store: MemoryStore::global(state, &collection).unwrap(),
                collection: collection.clone(),
            });
            names.insert(
                collection,
                notes.iter().map(|note| (*note).to_owned()).collect(),
            );
        }
        SharedGround {
            state: state.clone(),
            stores,
            names,
            project,
            space: GENERAL,
        }
    }

    fn in_collection(name: &str, collection: &str, evidence: Vec<String>) -> NoteItem {
        NoteItem {
            collection: collection.to_owned(),
            ..note(name, evidence)
        }
    }

    fn collection_item(name: &str, everywhere: bool) -> CollectionItem {
        CollectionItem {
            name: name.to_owned(),
            description: COLLECTION_DESCRIPTION.to_owned(),
            belongs: COLLECTION_BELONGS.to_owned(),
            excludes: String::new(),
            sensitive: false,
            everywhere,
        }
    }

    fn reasons(plan: &Plan) -> Vec<&str> {
        plan.dropped
            .iter()
            .map(|item| item.reason.as_str())
            .collect()
    }

    #[test]
    fn a_shared_note_is_written_into_its_collection_and_reverted_away() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let shared = ground(&state, &[(COLLECTION, &[])], None);
        let (evidence, refs) = evidence();
        let report = Report {
            memory: vec![in_collection(NOTE, COLLECTION, refs)],
            ..Report::default()
        };
        let plan = validate(&report, &[], None, Some(&shared), &evidence);

        let applied = apply(&plan, &[], None, Some(&shared), 7, MODEL).unwrap();

        let collection = Collection::new(COLLECTION).unwrap();
        let file = collection_dir(&state, &collection).join(NOTE);
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("{NOTE_BODY}\n"));
        let entries = shared.stores[0]
            .store
            .journal()
            .current(GLOBAL_SCOPE)
            .unwrap();
        assert_eq!(entries[0].meta.origin, EntryOrigin::Learner(7));
        let edit = &applied.edits[0];
        let store = note_store(&edit.path, &state, Path::new(PROJECT)).unwrap();
        assert_eq!(store.scope(), GLOBAL_SCOPE);
        let reverted = revert(edit, Some(&store), &EntryOrigin::External);
        assert_eq!(reverted.unwrap(), Reverted::Reverted);
        assert!(!file.exists());
        assert!(note_body(&shared.stores[0].store, NOTE).unwrap().is_none());
    }

    #[test_case(COLLECTION, OTHER_NOTE, true, None ; "a_new_note_in_a_visible_collection")]
    #[test_case(COLLECTION, OTHER_NOTE, false, Some(UNAVAILABLE) ; "shared_notes_off")]
    #[test_case(COLLECTION, NOTE, true, Some(SHARED_EXISTS) ; "a_shared_note_that_exists")]
    #[test_case(UNSEEN_COLLECTION, OTHER_NOTE, true, Some(NOT_VISIBLE) ; "a_collection_the_project_does_not_see")]
    #[test_case(LOCAL_COLLECTION, GLOBAL_LOOKALIKE, true, Some(BAD_NAME) ; "a_local_note_named_like_a_shared_one")]
    fn a_shared_note_only_adds_where_it_may(
        collection: &str,
        name: &str,
        enabled: bool,
        dropped: Option<&str>,
    ) {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let shared = ground(&state, &[(COLLECTION, &[NOTE])], None);
        let (evidence, refs) = evidence();
        let report = Report {
            memory: vec![in_collection(name, collection, refs)],
            ..Report::default()
        };

        let plan = validate(
            &report,
            &[],
            Some(&HashSet::new()),
            enabled.then_some(&shared),
            &evidence,
        );

        assert_eq!(reasons(&plan), Vec::from_iter(dropped));
        if dropped.is_none() {
            assert_eq!(plan.notes[0].collection, Collection::new(collection).ok());
        }
    }

    #[test_case(NEW_COLLECTION, 3, true, None ; "three_notes_seen_everywhere")]
    #[test_case(NEW_COLLECTION, 2, true, Some(FEW_NOTES) ; "two_notes")]
    #[test_case(NEW_COLLECTION, 3, false, Some(TARGETED_WITHOUT_PROJECT) ; "targeted_without_a_project")]
    #[test_case(COLLECTION, 3, true, Some(NAME_TAKEN) ; "a_name_in_use")]
    #[test_case(DEFAULT_COLLECTION, 3, true, Some(NAME_TAKEN) ; "the_default_collection")]
    fn a_new_collection_takes_its_notes_or_leaves_them_local(
        name: &str,
        notes: usize,
        everywhere: bool,
        dropped: Option<&str>,
    ) {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let shared = ground(&state, &[(COLLECTION, &[])], None);
        let (evidence, refs) = evidence();
        let report = Report {
            memory: NEW_NOTES[..notes]
                .iter()
                .map(|note| in_collection(note, name, refs.clone()))
                .collect(),
            collections: vec![collection_item(name, everywhere)],
            ..Report::default()
        };

        let plan = validate(
            &report,
            &[],
            Some(&HashSet::new()),
            Some(&shared),
            &evidence,
        );

        assert_eq!(reasons(&plan), Vec::from_iter(dropped));
        let created = Collection::new(name).ok().filter(|_| dropped.is_none());
        assert_eq!(plan.collections.len(), usize::from(created.is_some()));
        assert_eq!(plan.notes.len(), notes);
        assert!(plan.notes.iter().all(|note| note.collection == created));
    }

    #[test]
    fn a_targeted_collection_targets_the_folders_project() {
        let at = ProjectMatch {
            project: ProjectId::generate(),
            subpath: Subpath::root(),
            confirmed: true,
        };

        let planned = new_collection(&collection_item(NEW_COLLECTION, false), Some(&at)).unwrap();

        assert!(!planned.draft.everywhere);
        assert_eq!(
            planned.draft.targets,
            vec![Target {
                project: at.project,
                subpath: None,
            }]
        );
    }

    fn new_collection_report(refs: &[String], sensitive: bool) -> Report {
        targeted_collection_report(refs, sensitive, true)
    }

    fn targeted_collection_report(refs: &[String], sensitive: bool, everywhere: bool) -> Report {
        Report {
            memory: NEW_NOTES
                .iter()
                .map(|note| in_collection(note, NEW_COLLECTION, refs.to_vec()))
                .collect(),
            collections: vec![CollectionItem {
                sensitive,
                ..collection_item(NEW_COLLECTION, everywhere)
            }],
            ..Report::default()
        }
    }

    /// A folder under `root` an operator bound to a new project of its own.
    fn bound_folder(state: &StateDir, root: &TempDir, name: &str) -> (PathBuf, ProjectId) {
        let folder = root.path().join(name);
        fs::create_dir(&folder).unwrap();
        let project = SessionDatabase::open_state(&state.for_class(StateClass::Persistent))
            .unwrap()
            .project_registry()
            .create(name, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        projects::bind(state, &folder, project, DecidedBy::Operator).unwrap();
        (folder, project)
    }

    #[test]
    fn a_learned_collection_targets_the_resolved_project_and_shows_only_there() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let folders = TempDir::new().unwrap();
        let (here, project) = bound_folder(&state, &folders, HERE);
        let (elsewhere, _) = bound_folder(&state, &folders, ELSEWHERE);
        let resolver = visibility::session_resolver(&state);
        let memory = MemoryStore::for_cwd(&state, &here).unwrap();
        let shared = ground(&state, &[], resolver.project_for(&here, GENERAL));
        let (evidence, refs) = evidence();
        let plan = validate(
            &targeted_collection_report(&refs, false, false),
            &[],
            Some(&HashSet::new()),
            Some(&shared),
            &evidence,
        );

        apply(&plan, &[], Some(&memory), Some(&shared), 7, MODEL).unwrap();

        assert!(reasons(&plan).is_empty(), "{:?}", plan.dropped);
        let rows = MemoryJournal::open(&state)
            .unwrap()
            .collections()
            .list_shared()
            .unwrap();
        let created = Collection::new(NEW_COLLECTION).unwrap().scope();
        let row = rows.iter().find(|row| row.scope == created).unwrap();
        assert!(!row.everywhere);
        assert_eq!(
            row.targets,
            [Target {
                project,
                subpath: None,
            }]
        );
        let seen = |cwd: &Path| {
            let view = SpaceContext::detached().held();
            visibility::select(&*resolver, cwd, &view, rows.clone(), &HashMap::new())
                .iter()
                .any(|row| row.scope == created)
        };
        assert_eq!((seen(&here), seen(&elsewhere)), (true, false));
    }

    #[test]
    fn a_new_collection_is_created_as_the_learners_with_its_notes() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let memory = MemoryStore::for_cwd(&state, Path::new(PROJECT)).unwrap();
        let shared = ground(&state, &[], None);
        let (evidence, refs) = evidence();
        let plan = validate(
            &new_collection_report(&refs, true),
            &[],
            Some(&HashSet::new()),
            Some(&shared),
            &evidence,
        );

        let applied = apply(&plan, &[], Some(&memory), Some(&shared), 7, MODEL).unwrap();

        let collection = Collection::new(NEW_COLLECTION).unwrap();
        let row = MemoryJournal::open(&state)
            .unwrap()
            .collections()
            .get(&collection.scope())
            .unwrap()
            .unwrap();
        assert_eq!(row.created_by, CreatedBy::Learner);
        assert!(row.sensitive);
        assert!(row.everywhere);
        let store = MemoryStore::global(&state, &collection).unwrap();
        assert_eq!(note_names(&store).unwrap().len(), NEW_NOTES.len());
        assert!(note_names(&memory).unwrap().is_empty());
        assert!(
            applied
                .edits
                .iter()
                .all(|edit| global_note(&edit.path).is_some_and(|(at, _)| at == collection))
        );
    }

    #[test]
    fn created_collection_gets_the_runs_space() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let memory = MemoryStore::for_cwd(&state, Path::new(PROJECT)).unwrap();
        let space = space(&state, ELSEWHERE);
        let shared = SharedGround {
            space,
            ..ground(&state, &[], None)
        };
        let (evidence, refs) = evidence();
        let plan = validate(
            &new_collection_report(&refs, false),
            &[],
            Some(&HashSet::new()),
            Some(&shared),
            &evidence,
        );

        apply(&plan, &[], Some(&memory), Some(&shared), 7, MODEL).unwrap();

        let tree = memory.journal().spaces().tree().unwrap();
        assert_eq!(tree.home(ItemKind::Memory, NEW_COLLECTION), space);
    }

    #[test]
    fn notes_of_one_name_count_once_toward_a_new_collection() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let shared = ground(&state, &[], None);
        let (evidence, refs) = evidence();
        let mut report = new_collection_report(&refs, false);
        report.memory[2].name = report.memory[0].name.clone();

        let plan = validate(
            &report,
            &[],
            Some(&HashSet::new()),
            Some(&shared),
            &evidence,
        );

        assert_eq!(reasons(&plan), [FEW_NOTES]);
        assert!(plan.collections.is_empty());
        assert!(plan.notes.iter().all(|note| note.collection.is_none()));
    }

    #[test]
    fn notes_of_a_sensitive_collection_too_small_to_create_never_go_local() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let shared = ground(&state, &[], None);
        let (evidence, refs) = evidence();
        let mut report = new_collection_report(&refs, true);
        report.memory.pop();

        let plan = validate(
            &report,
            &[],
            Some(&HashSet::new()),
            Some(&shared),
            &evidence,
        );

        assert!(plan.notes.is_empty());
        assert_eq!(reasons(&plan), [KEPT_PRIVATE, KEPT_PRIVATE, FEW_NOTES]);
    }

    #[test]
    fn a_shared_note_written_meanwhile_is_never_overwritten() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let shared = ground(&state, &[(COLLECTION, &[])], None);
        let (evidence, refs) = evidence();
        let report = Report {
            memory: vec![in_collection(NOTE, COLLECTION, refs)],
            ..Report::default()
        };
        let plan = validate(&report, &[], None, Some(&shared), &evidence);
        let store = &shared.stores[0].store;
        store
            .write(NOTE, OTHER_RULE, &EntryOrigin::External)
            .unwrap();

        let applied = apply(&plan, &[], None, Some(&shared), 7, MODEL).unwrap();

        assert!(applied.edits.is_empty());
        assert_eq!(applied.counts.conflicted, 1);
        assert_eq!(
            applied.dropped,
            vec![Dropped::new(LearningTarget::Memory, NOTE, SHARED_EXISTS)]
        );
        assert_eq!(note_body(store, NOTE).unwrap().as_deref(), Some(OTHER_RULE));
    }

    #[test_case(false, false, NAME_TAKEN ; "a_name_taken_meanwhile")]
    #[test_case(true, false, CAP_REACHED ; "the_cap_reached_meanwhile")]
    #[test_case(false, true, NAME_TAKEN ; "a_sensitive_one_keeps_its_notes_out")]
    fn a_collection_refused_on_creation_leaves_its_notes_local(
        fill: bool,
        sensitive: bool,
        reason: &str,
    ) {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let memory = MemoryStore::for_cwd(&state, Path::new(PROJECT)).unwrap();
        let shared = ground(&state, &[], None);
        let (evidence, refs) = evidence();
        let plan = validate(
            &new_collection_report(&refs, sensitive),
            &[],
            Some(&HashSet::new()),
            Some(&shared),
            &evidence,
        );
        let journal = MemoryJournal::open(&state).unwrap();
        let draft = plan.collections[0].draft.clone();
        let names: Vec<String> = match fill {
            true => (0..MAX_SHARED_COLLECTIONS)
                .map(|index| format!("{FILLER_PREFIX}{index}"))
                .collect(),
            false => vec![NEW_COLLECTION.to_owned()],
        };
        for name in names {
            let _ = journal.collections().create(
                &Collection::new(&name).unwrap(),
                &draft,
                CreatedBy::Operator,
                GENERAL,
            );
        }

        let applied = apply(&plan, &[], Some(&memory), Some(&shared), 7, MODEL).unwrap();

        let mut dropped = vec![Dropped::filed(COLLECTION_TARGET, NEW_COLLECTION, reason)];
        if sensitive {
            dropped.extend(
                NEW_NOTES.map(|note| Dropped::new(LearningTarget::Memory, note, KEPT_PRIVATE)),
            );
        }
        assert_eq!(applied.dropped, dropped);
        let local = if sensitive { 0 } else { NEW_NOTES.len() };
        assert_eq!(note_names(&memory).unwrap().len(), local);
        assert!(
            applied
                .edits
                .iter()
                .all(|edit| global_note(&edit.path).is_none())
        );
    }

    fn note(name: &str, evidence: Vec<String>) -> NoteItem {
        NoteItem {
            name: name.to_owned(),
            content: NOTE_BODY.to_owned(),
            evidence,
            collection: LOCAL_COLLECTION.to_owned(),
        }
    }

    #[test]
    fn counts_say_what_became_of_each_item() {
        let dir = TempDir::new().unwrap();
        let state = caudra_storage::StateDir::from_path(dir.path().to_path_buf());
        let memory = MemoryStore::for_cwd(&state, &PathBuf::from("/work/project")).unwrap();
        memory
            .write(NOTE, &format!("{NOTE_BODY}\n"), &EntryOrigin::External)
            .unwrap();
        let existing = file(&dir, LearningTarget::Project, None).rewritten(&[RULE.to_owned()]);
        let files = [file(&dir, LearningTarget::Project, Some(&existing))];
        let (evidence, refs) = evidence();
        let mut report = block_report(LearningTarget::Project, RULE, Vec::new());
        if let Some(block) = &mut report.instructions.project {
            block.bullets.push(Bullet {
                text: OTHER_RULE.to_owned(),
                evidence: refs.clone(),
            });
        }
        report.memory = vec![
            note(NOTE, refs.clone()),
            note(OTHER_NOTE, refs),
            note(UNSUPPORTED_NOTE, Vec::new()),
        ];
        let plan = validate(&report, &files, Some(&HashSet::new()), None, &evidence);

        let applied = apply(&plan, &files, Some(&memory), None, 1, MODEL).unwrap();

        assert_eq!(
            applied.counts,
            RunCounts {
                proposed: 4,
                applied: 2,
                identical: 1,
                ..RunCounts::default()
            }
        );
        assert_eq!(plan.dropped[0].reason, NO_EVIDENCE);
    }

    #[test_case(true, NOTE, None ; "cited")]
    #[test_case(false, NOTE, Some(NO_EVIDENCE) ; "uncited")]
    #[test_case(true, "../escape", Some(BAD_NAME) ; "a_bad_name")]
    #[test_case(true, OTHER_NOTE, Some(UNKNOWN_NOTE) ; "a_note_that_does_not_exist")]
    fn a_contradicted_note_needs_evidence_and_a_note(
        cited: bool,
        name: &str,
        dropped: Option<&str>,
    ) {
        let (evidence, refs) = evidence();
        let report = Report {
            contradicted: vec![Contradiction {
                name: name.to_owned(),
                evidence: match cited {
                    true => refs[..1].to_vec(),
                    false => Vec::new(),
                },
                reason: CONTRADICTION.to_owned(),
            }],
            ..Report::default()
        };
        let notes = HashSet::from([NOTE.to_owned()]);

        let plan = validate(&report, &[], Some(&notes), None, &evidence);

        let reasons: Vec<&str> = plan
            .dropped
            .iter()
            .map(|item| item.reason.as_str())
            .collect();
        assert_eq!(reasons, Vec::from_iter(dropped));
        assert_eq!(plan.contradicted.len(), usize::from(dropped.is_none()));
        assert_eq!(plan.proposed, 0);
    }
}
