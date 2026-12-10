//! What a dreaming run reports, and what Caudra makes of it: each operation is
//! checked against the notes the run was shown, then becomes one group of
//! note changes that applies whole or not at all, journaled as the run's.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Component, Path};
use std::sync::LazyLock;

use caudra_config::LearningTarget;
use caudra_storage::learning::LearningEdit;
use caudra_storage::memory_collections::{Collection, LOCAL_COLLECTION};
use caudra_storage::memory_groups::{BodyChange, Expected, Holds, NoteChange};
use caudra_storage::memory_journal::EntryOrigin;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::anchors::{LINE_SUFFIX, git_status, volatile};
use super::collections::{self, CollectionChange, CollectionGround};
use super::index::{PlannedIndex, is_index};
use super::{MARKDOWN_SUFFIX, Place, ShownNote};
use crate::learning::apply::{
    BAD_NAME, COLLECTION_TARGET, CollectionItem, Dropped, EMPTY, Evidence, MAX_NOTE_BYTES,
    NO_EVIDENCE, NOT_VISIBLE, SECRET, TOO_LONG,
};
use crate::learning::problem;
use crate::learning::skills::{self, SkillItem, SkillRemoval};
use crate::memory::search::{significant_words, stems};
use crate::memory::store::note_name;
use crate::permissions::review::redact_text;

/// Operations one run may apply; the rest are dropped.
pub const MAX_OPS: usize = 12;
/// Cue words one note may carry.
pub const MAX_CUES: usize = 8;
pub const MAX_CUE_BYTES: usize = 40;
/// What a learned edit that changes a note's cue words is filed under.
pub const CUES_TARGET: &str = "cues";
/// The target of a ledger edit that marks a note found still true, its
/// before and after the times, in milliseconds, it last was.
pub const VERIFIED_TARGET: &str = "verified";
pub const NOT_SHOWN: &str = "names a note the dream was not shown";
pub const TOUCHED: &str = "names a note an earlier operation changed";
pub const OVER_CAP: &str = "over the operation cap";
pub const MALFORMED: &str = "not a valid operation";
pub const TWO_PLACES: &str = "merges notes from different places";
pub const SAME_PLACE: &str = "moves a note to where it is";
pub const MIRRORED_TARGET: &str =
    "only a project's own note may move into a collection mirrored from a hub";
pub const EXISTS: &str = "would overwrite a note the dream was not shown";
pub const BAD_CUES: &str = "cue words must be 1 to 8 short single-line words";
pub const UNSUPPORTED: &str = "cites no history that bears on it";
pub const NOT_DUPLICATES: &str = "merges notes that were not shown as one duplicate cluster";
pub const JUDGED_DISTINCT: &str = "merges a note judged no duplicate of the rest";
pub const UNSETTLED: &str = "changes a note the dream left unresolved";
/// What a merge's provenance records the cluster it came from as.
pub const CLUSTER_PREFIX: &str = "duplicates: ";
/// How a report cites a file of the project, as `file:<path>` or
/// `file:<path>:<line>`, which supports a revision or a confirmation but
/// never a retirement.
pub const FILE_PREFIX: &str = "file:";
/// Why a revision or merge waits for the user instead of applying.
pub const LOSSY: &str = "held for review: drops much of what the notes said";
/// Why a revision that only files back waits for the user: it changes where
/// the note says work stands in git, which only history or a check of git
/// settles.
pub const STATUS_FROM_FILES: &str =
    "held for review: changes a git status that files cannot settle";
/// The share of what a note said, in significant word stems, that a
/// revision or merge may drop and still apply on its own.
const LOSSY_SHARE: f64 = 0.25;
/// Fewer stems dropped than this never make a change lossy, so a small
/// note may lose a line.
const MIN_DROPPED_STEMS: usize = 12;

const SENTENCE_ENDS: &[char] = &['.', ';'];

/// Where one sentence of a note ends and the next starts.
static SENTENCE_BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.;]\s+|\n").expect("sentence break regex"));

/// The shape a dreaming run reports in, given to it as its `output_schema`.
pub static OUTPUT_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    let strings = json!({"type": "array", "items": {"type": "string"}});
    json!({
        "type": "object",
        "properties": {
            "ops": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "op": {
                            "type": "string",
                            "enum": [
                                "revise", "merge", "retire", "confirm", "keywords", "index",
                                "move", "create_collection", "edit_collection",
                                "retire_collection",
                            ],
                        },
                        "name": {"type": "string"},
                        "from": {"type": ["array", "string"], "items": {"type": "string"}},
                        "to": {"type": "string"},
                        "into": {"type": "string"},
                        "description": {"type": "string"},
                        "belongs": {"type": "string"},
                        "excludes": {"type": "string"},
                        "sensitive": {"type": "boolean"},
                        "everywhere": {"type": "boolean"},
                        "content": {"type": "string"},
                        "cues": strings,
                        "evidence": strings,
                        "reason": {"type": "string"},
                        "rows": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "topic": {"type": "string"},
                                    "cue": {"type": "string"},
                                    "notes": strings,
                                },
                                "required": ["topic", "cue", "notes"],
                            },
                        },
                    },
                    "required": ["op"],
                },
            },
            "unresolved": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {"name": {"type": "string"}, "reason": {"type": "string"}},
                    "required": ["name", "reason"],
                },
            },
            "skills": skills::schema(),
            "skill_removals": skills::removal_schema(),
            "summary": {"type": "string"},
        },
        "required": ["summary"],
    })
});

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DreamReport {
    /// Kept raw, so one malformed operation drops only itself.
    #[serde(default)]
    pub ops: Vec<Value>,
    #[serde(default)]
    pub unresolved: Vec<Unresolved>,
    /// Procedures to propose as skills.
    #[serde(default)]
    pub skills: Vec<SkillItem>,
    /// Skills earlier drafts wrote to propose removing.
    #[serde(default)]
    pub skill_removals: Vec<SkillRemoval>,
    #[serde(default)]
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unresolved {
    pub name: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Op {
    Revise {
        name: String,
        content: String,
        #[serde(default)]
        evidence: Vec<String>,
    },
    Merge {
        from: Vec<String>,
        into: String,
        content: String,
        #[serde(default)]
        evidence: Vec<String>,
    },
    Retire {
        name: String,
        #[serde(default)]
        evidence: Vec<String>,
    },
    Confirm {
        name: String,
        #[serde(default)]
        evidence: Vec<String>,
    },
    Keywords {
        name: String,
        cues: Vec<String>,
    },
    /// Moves note `name` from collection `from` to collection `to`, either
    /// of them `local` for the project's own memory.
    Move {
        name: String,
        from: String,
        to: String,
        #[serde(default)]
        evidence: Vec<String>,
    },
    CreateCollection(CollectionItem),
    EditCollection {
        name: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        belongs: Option<String>,
        #[serde(default)]
        excludes: Option<String>,
        /// Only ever marks the collection sensitive.
        #[serde(default)]
        sensitive: bool,
    },
    RetireCollection {
        name: String,
    },
}

impl Op {
    fn label(&self) -> String {
        match self {
            Self::Revise { name, .. }
            | Self::Retire { name, .. }
            | Self::Confirm { name, .. }
            | Self::Keywords { name, .. }
            | Self::Move { name, .. }
            | Self::EditCollection { name, .. }
            | Self::RetireCollection { name } => name.clone(),
            Self::Merge { into, .. } => into.clone(),
            Self::CreateCollection(item) => item.name.clone(),
        }
    }

    /// What a dropped operation is filed under.
    fn target(&self) -> &'static str {
        match self {
            Self::CreateCollection(_)
            | Self::EditCollection { .. }
            | Self::RetireCollection { .. } => COLLECTION_TARGET,
            _ => LearningTarget::Memory.as_str(),
        }
    }
}

/// The path a file reference names, from the project's root, when it is one:
/// relative, and with no `.` or `..` in it.
pub fn file_reference(reference: &str) -> Option<&str> {
    let rest = reference.strip_prefix(FILE_PREFIX)?;
    let path = LINE_SUFFIX
        .find(rest)
        .map_or(rest, |suffix| &rest[..suffix.start()]);
    let normal = !path.is_empty()
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    normal.then_some(path)
}

impl DreamReport {
    /// Every reference the report cites, for [`Evidence`] to resolve.
    pub fn cited(&self) -> HashSet<String> {
        let skills = self.skills.iter().flat_map(|skill| skill.evidence.clone());
        let removals = self
            .skill_removals
            .iter()
            .flat_map(|removal| removal.evidence.clone());
        self.ops
            .iter()
            .filter_map(|op| op.get("evidence")?.as_array())
            .flatten()
            .filter_map(|reference| Some(reference.as_str()?.to_owned()))
            .chain(skills)
            .chain(removals)
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Revise,
    Merge,
    Retire,
    Confirm,
    Keywords,
    Move,
    CreateCollection,
    EditCollection,
    RetireCollection,
}

impl OpKind {
    /// When an operation of this kind applies: a collection is created
    /// before notes move into it, and retired once they moved out.
    fn order(self) -> u8 {
        match self {
            Self::CreateCollection => 0,
            Self::RetireCollection => 2,
            _ => 1,
        }
    }
}

/// One checked operation: the notes it changes in one place, as one group,
/// and the edits the ledger keeps to revert it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedOp {
    pub kind: OpKind,
    pub place: Place,
    pub changes: Vec<NoteChange>,
    pub edits: Vec<LearningEdit>,
    pub evidence: Vec<String>,
    /// It changes a note edited outside Caudra or brought back by a revert,
    /// or a collection an operator changed since a dream last took it, so
    /// it waits for the user to accept it rather than applying.
    pub proposal: bool,
    /// Where a move writes its note, and the change it makes there.
    pub arrival: Option<(Place, NoteChange)>,
    /// What a collection operation changes in the collection's row.
    pub collection: Option<CollectionChange>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DreamPlan {
    pub ops: Vec<PlannedOp>,
    pub dropped: Vec<Dropped>,
    pub proposed: usize,
    /// The rows that replace the project's index, when the run wrote one.
    pub index: Option<PlannedIndex>,
}

/// Checks each operation against `shown`, the notes the run was given by
/// address, `exists`, every live address in the places it dreams over, and
/// `collections`, the collections it sees. An operation that fails a check
/// is dropped whole and the rest stand. A new collection stands only when
/// at least [`MIN_COLLECTION_NOTES`](crate::learning::apply::MIN_COLLECTION_NOTES)
/// notes move into it, and a retired one only when the run's operations
/// leave it empty. Collections are created first and retired last. The
/// `index` operation is counted and left to [`super::index::validate`].
pub fn validate(
    report: &DreamReport,
    shown: &HashMap<String, ShownNote>,
    exists: &HashSet<String>,
    evidence: &Evidence,
    files: &HashSet<String>,
    collections: &CollectionGround,
) -> DreamPlan {
    let mut plan = DreamPlan::default();
    let unresolved: HashSet<&str> = report
        .unresolved
        .iter()
        .map(|unresolved| unresolved.name.as_str())
        .collect();
    let ops: Vec<Result<Op, String>> = report
        .ops
        .iter()
        .filter(|raw| !is_index(raw))
        .map(|raw| serde_json::from_value::<Op>(raw.clone()).map_err(|_| raw.to_string()))
        .collect();
    let creating: HashSet<String> = ops
        .iter()
        .filter_map(|op| match op {
            Ok(Op::CreateCollection(item)) => Some(item.name.trim().to_owned()),
            _ => None,
        })
        .collect();
    let ground = Ground {
        shown,
        exists,
        evidence,
        files,
        collections,
        creating: &creating,
    };
    plan.proposed = report.ops.len();
    let mut touched: HashSet<String> = HashSet::new();
    for op in ops {
        let op = match op {
            Ok(op) => op,
            Err(raw) => {
                plan.dropped.push(dropped(&raw, MALFORMED));
                continue;
            }
        };
        let checked =
            match plan.ops.len() >= MAX_OPS {
                true => Err(OVER_CAP),
                false => check(&op, &ground, &touched).and_then(|planned| {
                    match planned.changes.iter().any(|change| {
                        unresolved.contains(planned.place.address(&change.name).as_str())
                    }) {
                        true => Err(UNSETTLED),
                        false => Ok(planned),
                    }
                }),
            };
        match checked {
            Ok(mut planned) => {
                let lossy = matches!(planned.kind, OpKind::Revise | OpKind::Merge)
                    && drops_much(&planned.edits);
                if lossy {
                    planned.evidence.push(LOSSY.to_owned());
                }
                let status_from_files = planned.kind == OpKind::Revise
                    && files_only(&planned.evidence)
                    && changes_status(&planned.edits);
                if status_from_files {
                    planned.evidence.push(STATUS_FROM_FILES.to_owned());
                }
                let foreign = matches!(
                    planned.kind,
                    OpKind::Revise | OpKind::Merge | OpKind::Retire | OpKind::Move
                ) && planned.changes.iter().any(|change| {
                    shown
                        .get(&planned.place.address(&change.name))
                        .is_some_and(|note| {
                            matches!(
                                note.origin,
                                EntryOrigin::External
                                    | EntryOrigin::Revert(_)
                                    | EntryOrigin::Synced
                            )
                        })
                });
                planned.proposal |= lossy || foreign || status_from_files;
                touched.extend(planned.edits.iter().map(|edit| edit.path.clone()));
                touched.extend(
                    planned
                        .changes
                        .iter()
                        .map(|change| planned.place.address(&change.name)),
                );
                plan.ops.push(planned);
            }
            Err(reason) => plan
                .dropped
                .push(Dropped::filed(op.target(), &op.label(), reason)),
        }
    }
    collections::settle(&mut plan, exists, collections);
    plan.ops.sort_by_key(|op| op.kind.order());
    plan
}

/// What one operation is checked against.
struct Ground<'a> {
    shown: &'a HashMap<String, ShownNote>,
    exists: &'a HashSet<String>,
    evidence: &'a Evidence,
    files: &'a HashSet<String>,
    collections: &'a CollectionGround,
    /// The names the report's `create_collection` operations give.
    creating: &'a HashSet<String>,
}

/// Whether the note `edits` write drops much of what the notes they replace
/// said: more than [`LOSSY_SHARE`] of their significant word stems, and at
/// least [`MIN_DROPPED_STEMS`]. Rewording keeps most stems. A sentence that
/// records a status, which a dream is asked to drop, never counts.
fn drops_much(edits: &[LearningEdit]) -> bool {
    let Some(written) = edits.first().and_then(|edit| edit.after.as_deref()) else {
        return false;
    };
    let kept = stems(&significant_words(written));
    let said: BTreeSet<String> = edits
        .iter()
        .filter_map(|edit| edit.before.as_deref())
        .flat_map(|before| SENTENCE_BREAK.split(before))
        .filter(|sentence| !volatile(sentence))
        .flat_map(|sentence| stems(&significant_words(sentence)))
        .collect();
    let dropped = said.difference(&kept).count();
    dropped >= MIN_DROPPED_STEMS && dropped as f64 > LOSSY_SHARE * said.len() as f64
}

/// Whether `evidence` cites files and nothing else.
fn files_only(evidence: &[String]) -> bool {
    !evidence.is_empty()
        && evidence
            .iter()
            .all(|reference| file_reference(reference).is_some())
}

/// Whether `edits` add, drop or reword a sentence that says where work
/// stands in git.
fn changes_status(edits: &[LearningEdit]) -> bool {
    edits
        .iter()
        .any(|edit| status_claims(edit.before.as_deref()) != status_claims(edit.after.as_deref()))
}

fn status_claims(text: Option<&str>) -> BTreeSet<&str> {
    text.into_iter()
        .flat_map(|text| SENTENCE_BREAK.split(text))
        .map(|sentence| sentence.trim().trim_end_matches(SENTENCE_ENDS))
        .filter(|sentence| git_status(sentence))
        .collect()
}

fn dropped(item: &str, reason: &str) -> Dropped {
    Dropped {
        target: LearningTarget::Memory.as_str().to_owned(),
        item: item.to_owned(),
        reason: reason.to_owned(),
    }
}

/// Checks one operation. `files` holds the file references the report cites
/// that [`citable`](super::anchors::citable) admits, which back a `revise` or
/// `confirm` as history does.
fn check(
    op: &Op,
    ground: &Ground<'_>,
    touched: &HashSet<String>,
) -> Result<PlannedOp, &'static str> {
    let Ground {
        shown,
        exists,
        evidence,
        files,
        collections,
        creating,
    } = ground;
    let note = |address: &String| -> Result<&ShownNote, &'static str> {
        if touched.contains(address) {
            return Err(TOUCHED);
        }
        shown.get(address).ok_or(NOT_SHOWN)
    };
    let cited = |cited: &[String]| evidence.sessions(cited).1;
    let cited_or_read = |references: &[String]| {
        let mut supported = cited(references);
        supported.extend(
            references
                .iter()
                .filter(|reference| files.contains(*reference))
                .cloned(),
        );
        supported
    };
    match op {
        Op::Revise {
            name,
            content,
            evidence,
        } => {
            let note = note(name)?;
            let content = checked_content(content)?;
            let cited = cited_or_read(evidence);
            if cited.is_empty() && !note.failed_check {
                return Err(NO_EVIDENCE);
            }
            Ok(PlannedOp {
                kind: OpKind::Revise,
                place: note.place.clone(),
                changes: vec![rewrite(note, content.clone())],
                edits: vec![edit(note, Some(content), &cited)],
                evidence: cited,
                proposal: false,
                arrival: None,
                collection: None,
            })
        }
        Op::Merge {
            from,
            into,
            content,
            evidence,
        } => {
            let content = checked_content(content)?;
            let sources = from
                .iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|source| *source != into)
                .map(note)
                .collect::<Result<Vec<_>, _>>()?;
            let place = sources.first().ok_or(MALFORMED)?.place.clone();
            if sources.iter().any(|source| source.place != place) {
                return Err(TWO_PLACES);
            }
            let target = match shown.contains_key(into) {
                true => Some(note(into)?),
                false if exists.contains(into) => return Err(EXISTS),
                false => None,
            };
            if target.is_some_and(|target| target.place != place) {
                return Err(TWO_PLACES);
            }
            one_cluster(sources.iter().copied().chain(target))?;
            let mut cited = cited(evidence);
            let into_name = match target {
                Some(target) => target.name.clone(),
                None => new_name(&place, into)?,
            };
            let mut changes = vec![NoteChange {
                name: into_name.clone(),
                expected: Expected {
                    body: target.map_or(Holds::Absent, |target| Holds::Body(target.hash)),
                    cues: None,
                },
                body: BodyChange::Write(content.clone()),
                cues: None,
                verified: None,
            }];
            let mut edits = vec![LearningEdit {
                target: LearningTarget::Memory.as_str().to_owned(),
                path: place.address(&into_name),
                before: target.map(|target| target.body.clone()),
                after: Some(content),
                evidence: evidence_json(&cited),
            }];
            for source in &sources {
                changes.push(remove(source));
                edits.push(edit(source, None, &cited));
            }
            let mut merged: Vec<String> = sources
                .iter()
                .chain(target.as_slice())
                .map(|note| note.place.address(&note.name))
                .collect();
            merged.sort();
            cited.push(format!("{CLUSTER_PREFIX}{}", merged.join(", ")));
            Ok(PlannedOp {
                kind: OpKind::Merge,
                place,
                changes,
                edits,
                evidence: cited,
                proposal: false,
                arrival: None,
                collection: None,
            })
        }
        Op::Retire { name, evidence } => {
            let note = note(name)?;
            let cited = cited(evidence);
            if cited.is_empty() {
                return Err(UNSUPPORTED);
            }
            Ok(PlannedOp {
                kind: OpKind::Retire,
                place: note.place.clone(),
                changes: vec![remove(note)],
                edits: vec![edit(note, None, &cited)],
                evidence: cited,
                proposal: false,
                arrival: None,
                collection: None,
            })
        }
        Op::Confirm { name, evidence } => {
            let note = note(name)?;
            let cited = cited_or_read(evidence);
            if cited.is_empty() {
                return Err(NO_EVIDENCE);
            }
            Ok(PlannedOp {
                kind: OpKind::Confirm,
                place: note.place.clone(),
                changes: vec![NoteChange {
                    name: note.name.clone(),
                    expected: Expected {
                        body: Holds::Body(note.hash),
                        cues: None,
                    },
                    body: BodyChange::Keep,
                    cues: None,
                    verified: None,
                }],
                edits: Vec::new(),
                evidence: cited,
                proposal: false,
                arrival: None,
                collection: None,
            })
        }
        Op::Keywords { name, cues } => {
            let note = note(name)?;
            let cues = checked_cues(cues)?;
            Ok(PlannedOp {
                kind: OpKind::Keywords,
                place: note.place.clone(),
                changes: vec![NoteChange {
                    name: note.name.clone(),
                    expected: Expected {
                        body: Holds::Body(note.hash),
                        cues: Some(note.cues.clone()),
                    },
                    body: BodyChange::Keep,
                    cues: Some(cues.clone()),
                    verified: None,
                }],
                edits: vec![LearningEdit {
                    target: CUES_TARGET.to_owned(),
                    path: note.place.address(&note.name),
                    before: Some(cues_json(&note.cues)),
                    after: Some(cues_json(&cues)),
                    evidence: evidence_json(&[]),
                }],
                evidence: Vec::new(),
                proposal: false,
                arrival: None,
                collection: None,
            })
        }
        Op::Move {
            name,
            from,
            to,
            evidence,
        } => {
            let from = place_named(from)?;
            let note = note(&from.address(name))?;
            let to = place_named(to)?;
            if to == from {
                return Err(SAME_PLACE);
            }
            if let Place::Collection(collection) = &to {
                match collections.rows.get(collection) {
                    Some(seen) if seen.mirrored && from != Place::Project => {
                        return Err(MIRRORED_TARGET);
                    }
                    Some(_) => {}
                    None if creating.contains(collection.as_str()) => {}
                    None => return Err(NOT_VISIBLE),
                }
            }
            if exists.contains(&to.address(&note.name)) {
                return Err(EXISTS);
            }
            let cited = cited(evidence);
            let mut edits = vec![edit(note, None, &cited)];
            edits.push(LearningEdit {
                target: LearningTarget::Memory.as_str().to_owned(),
                path: to.address(&note.name),
                before: None,
                after: Some(note.body.clone()),
                evidence: evidence_json(&cited),
            });
            let arrival = NoteChange {
                name: note.name.clone(),
                expected: Expected {
                    body: Holds::Absent,
                    cues: None,
                },
                body: BodyChange::Write(note.body.clone()),
                cues: None,
                verified: None,
            };
            Ok(PlannedOp {
                kind: OpKind::Move,
                proposal: collections.held(&from, &to),
                place: from,
                changes: vec![remove(note)],
                edits,
                evidence: cited,
                arrival: Some((to, arrival)),
                collection: None,
            })
        }
        Op::CreateCollection(item) => collections::check_create(item, collections),
        Op::EditCollection {
            name,
            description,
            belongs,
            excludes,
            sensitive,
        } => collections::check_edit(
            name,
            [description, belongs, excludes].map(Option::as_deref),
            *sensitive,
            collections,
        ),
        Op::RetireCollection { name } => collections::check_retire(name, collections),
    }
}

/// The place a move names as `local` or a collection's name.
fn place_named(name: &str) -> Result<Place, &'static str> {
    match name.trim() {
        LOCAL_COLLECTION => Ok(Place::Project),
        name => Collection::new(name)
            .map(Place::Collection)
            .map_err(|_| NOT_VISIBLE),
    }
}

/// Whether every note of a merge was shown in one duplicate cluster, none of
/// them judged distinct from the rest.
fn one_cluster<'a>(notes: impl Iterator<Item = &'a ShownNote>) -> Result<(), &'static str> {
    let mut head = None;
    for note in notes {
        let cluster = note.cluster.as_ref().ok_or(NOT_DUPLICATES)?;
        if *head.get_or_insert(cluster.head.as_str()) != cluster.head {
            return Err(NOT_DUPLICATES);
        }
        if cluster.judged == Some(false) {
            return Err(JUDGED_DISTINCT);
        }
    }
    head.map(|_| ()).ok_or(MALFORMED)
}

fn checked_content(content: &str) -> Result<String, &'static str> {
    let content = content.trim();
    match () {
        _ if content.is_empty() => Err(EMPTY),
        _ if content.len() > MAX_NOTE_BYTES => Err(TOO_LONG),
        _ if redact_text(content) != content => Err(SECRET),
        _ => problem::check(content).map(|()| format!("{content}\n")),
    }
}

fn checked_cues(cues: &[String]) -> Result<Vec<String>, &'static str> {
    let cues: Vec<String> = cues.iter().map(|cue| cue.trim().to_lowercase()).collect();
    let valid = (1..=MAX_CUES).contains(&cues.len())
        && cues.iter().all(|cue| {
            !cue.is_empty()
                && cue.len() <= MAX_CUE_BYTES
                && !cue.contains(['\n', '\r'])
                && redact_text(cue) == *cue
        });
    valid.then_some(cues).ok_or(BAD_CUES)
}

/// The note name a merge into a new address writes, in `place`.
fn new_name(place: &Place, address: &str) -> Result<String, &'static str> {
    let name = place.name_in(address).ok_or(TWO_PLACES)?;
    let name = note_name(name).map_err(|_| BAD_NAME)?;
    name.ends_with(MARKDOWN_SUFFIX)
        .then_some(name)
        .ok_or(BAD_NAME)
}

fn rewrite(note: &ShownNote, content: String) -> NoteChange {
    NoteChange {
        name: note.name.clone(),
        expected: Expected {
            body: Holds::Body(note.hash),
            cues: None,
        },
        body: BodyChange::Write(content),
        cues: None,
        verified: None,
    }
}

fn remove(note: &ShownNote) -> NoteChange {
    NoteChange {
        body: BodyChange::Remove,
        ..rewrite(note, String::new())
    }
}

fn edit(note: &ShownNote, after: Option<String>, cited: &[String]) -> LearningEdit {
    LearningEdit {
        target: LearningTarget::Memory.as_str().to_owned(),
        path: note.place.address(&note.name),
        before: Some(note.body.clone()),
        after,
        evidence: evidence_json(cited),
    }
}

pub fn cues_json(cues: &[String]) -> String {
    serde_json::to_string(cues).unwrap_or_default()
}

fn evidence_json(cited: &[String]) -> String {
    serde_json::to_string(cited).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("file:src/writer.rs", Some("src/writer.rs") ; "a_path")]
    #[test_case("file:src/writer.rs:12", Some("src/writer.rs") ; "a_line")]
    #[test_case("file:src/writer.rs:12-20", Some("src/writer.rs") ; "a_range")]
    #[test_case("file:../outside.rs", None ; "a_parent")]
    #[test_case("file:/etc/passwd", None ; "an_absolute_path")]
    #[test_case("file:./src/writer.rs", None ; "a_current_directory")]
    #[test_case("file:", None ; "nothing")]
    #[test_case("src/writer.rs", None ; "no_prefix")]
    fn file_references(reference: &str, expected: Option<&str>) {
        assert_eq!(file_reference(reference), expected);
    }
}
