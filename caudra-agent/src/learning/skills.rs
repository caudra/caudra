//! Skill drafts: a procedure the learner or a dream saw work in at least
//! three sessions, proposed as a skill for the user to accept in `/learn`.
//! Nothing reaches a skills directory before the user accepts it. A draft
//! named like a skill an earlier draft wrote is a proposed patch of it, and a
//! run may propose removing such a skill, never one a draft did not write.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use caudra_config::decisions::FeatureMode;
use caudra_storage::learning::{LearningEdit, LearningStore, Proposal};
use caudra_storage::sessions::SessionError;
use caudra_storage::{StorageError, atomic_write_permissions};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;
use tracing::{info, warn};

use super::apply::{Dropped, EMPTY, Evidence, Reverted, SECRET, TOO_LONG};
use super::targets::read_optional;
use crate::decisions::skill_candidate::Procedure;
use crate::decisions::{DecisionContext, DecisionFeature, Decisions};
use crate::permissions::review::redact_text;
use crate::tools::native::skill::{SKILL_FILE, SkillTool, project_skill_dir};

/// What a learned edit that writes a skill file is filed under.
pub const SKILL_TARGET: &str = "skill";
/// Distinct sessions a draft must cite.
pub const SKILL_SESSIONS: usize = 3;
pub const MAX_SKILL_BYTES: usize = 8 * 1024;
const MAX_DESCRIPTION_BYTES: usize = 240;
const MAX_NAME_BYTES: usize = 64;
const NAME_SEPARATOR: char = '-';
/// How much skill text one prompt shows; a skill past it cannot be patched.
const SHOWN_BYTES: usize = 16 * 1024;
const NEW_FILE_MODE: u32 = 0o644;
pub const FEW_SESSIONS: &str = "a skill needs a procedure seen working in three sessions";
pub const FEW_REMOVAL_SESSIONS: &str = "removing a skill needs evidence from three sessions";
pub const BAD_SKILL_NAME: &str = "a skill name is 1 to 64 lowercase letters, digits and dashes";
pub const BAD_DESCRIPTION: &str = "a skill needs a one-line description";
pub const TAKEN: &str = "names a skill no draft wrote";
pub const NOT_SHOWN: &str = "names a skill the run was not shown";
pub const AWAITING_REVIEW: &str = "a proposal for this skill awaits review";
pub const REJECTED: &str = "the user rejected a draft of this skill";
pub const KEPT: &str = "the user kept this skill when its removal was proposed";
pub const UNCHANGED: &str = "repeats the skill as it is";
pub const NOT_A_PROCEDURE: &str = "judged no reusable procedure";

/// The `skills` field of a learner's or a dreamer's report.
pub fn schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "description": {"type": "string"},
                "content": {"type": "string"},
                "evidence": {"type": "array", "items": {"type": "string"}},
            },
            "required": ["name", "description", "content", "evidence"],
        },
    })
}

/// The `skill_removals` field of a learner's or a dreamer's report.
pub fn removal_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "evidence": {"type": "array", "items": {"type": "string"}},
            },
            "required": ["name", "evidence"],
        },
    })
}

/// A skill a run reports.
#[derive(Debug, Clone, Deserialize)]
pub struct SkillItem {
    pub name: String,
    pub description: String,
    pub content: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// A skill an earlier draft wrote that a run reports wrong or obsolete.
#[derive(Debug, Clone, Deserialize)]
pub struct SkillRemoval {
    pub name: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// A skill an accepted draft wrote, as its file reads now.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Drafted {
    path: PathBuf,
    text: String,
    /// The prompt shows it whole, so a draft may patch it.
    shown: bool,
}

/// What a run checks its drafts and removals against: where a new skill
/// goes, the skills earlier drafts wrote, the names other skills take, the
/// proposals the user has yet to settle, the drafts the user turned down, and
/// the skills the user kept, as they read now, when their removal was proposed.
#[derive(Debug, Clone, Default)]
pub struct SkillGround {
    dir: PathBuf,
    drafted: BTreeMap<String, Drafted>,
    taken: HashSet<String>,
    open: HashSet<String>,
    rejected: HashSet<String>,
    kept: HashSet<String>,
}

impl SkillGround {
    /// The ground of a project with no skills, whose drafts go to `dir`.
    #[cfg(test)]
    pub fn fresh(dir: PathBuf) -> Self {
        Self {
            dir,
            ..Self::default()
        }
    }

    /// The ground of `project`, whose checkout is at `root`.
    pub fn read(
        learning: &LearningStore,
        project: &str,
        root: &Path,
    ) -> Result<Self, SessionError> {
        let edits = learning.target_edits(project, SKILL_TARGET)?;
        let open = edits
            .iter()
            .filter(|stored| stored.proposal == Some(Proposal::Open))
            .map(|stored| stored.edit.path.clone())
            .collect();
        let rejected = edits
            .iter()
            .filter(|stored| {
                stored.proposal == Some(Proposal::Rejected) && stored.edit.before.is_none()
            })
            .map(|stored| stored.edit.path.clone())
            .collect();
        let standing: BTreeSet<&str> = edits
            .iter()
            .filter(|stored| stored.standing())
            .map(|stored| stored.edit.path.as_str())
            .collect();
        let refused_removals: HashSet<(&str, &str)> = edits
            .iter()
            .filter(|stored| {
                stored.proposal == Some(Proposal::Rejected) && stored.edit.after.is_none()
            })
            .filter_map(|stored| Some((stored.edit.path.as_str(), stored.edit.before.as_deref()?)))
            .collect();
        let mut room = SHOWN_BYTES;
        let mut drafted = BTreeMap::new();
        let mut kept = HashSet::new();
        for key in standing {
            let path = PathBuf::from(key);
            let (Some(name), Ok(Some(text))) = (skill_name(&path), read_optional(&path)) else {
                continue;
            };
            let shown = text.len() <= room;
            if shown {
                room -= text.len();
            }
            if refused_removals.contains(&(key, text.as_str())) {
                kept.insert(name.clone());
            }
            drafted.insert(name, Drafted { path, text, shown });
        }
        let taken = SkillTool::in_project(root)
            .inventory()
            .into_iter()
            .map(|skill| skill.name)
            .filter(|name| !drafted.contains_key(name))
            .collect();
        Ok(Self {
            dir: project_skill_dir(root),
            drafted,
            taken,
            open,
            rejected,
            kept,
        })
    }

    /// The prompt section that says where drafts go and shows the skills
    /// earlier drafts wrote.
    pub fn section(&self) -> String {
        let mut section = format!(
            "## Skills\n\nAn accepted draft is written to `{}/<name>/{SKILL_FILE}`.\n",
            self.dir.display()
        );
        if self.drafted.is_empty() {
            section.push_str("No earlier draft wrote a skill yet.\n");
            return section;
        }
        section.push_str(
            "Skills earlier drafts wrote, which a draft of the same name patches and \
             `skill_removals` may propose removing:\n",
        );
        for (name, drafted) in &self.drafted {
            let _ = write!(section, "\n### `{name}`\n\n");
            match drafted.shown {
                true => {
                    let _ = writeln!(
                        section,
                        "````markdown\n{}\n````",
                        redact_text(drafted.text.trim_end())
                    );
                }
                false => section.push_str("(too long to show; it cannot be patched or removed)\n"),
            }
        }
        section
    }
}

/// A checked draft, and the edit that proposes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDraft {
    pub name: String,
    pub description: String,
    pub content: String,
    pub sessions: usize,
    pub edit: LearningEdit,
}

/// Checks each reported skill against `ground` and the evidence it cites.
/// A draft that fails a check is dropped and the rest stand.
pub fn validate(
    items: &[SkillItem],
    ground: &SkillGround,
    evidence: &Evidence,
) -> (Vec<SkillDraft>, Vec<Dropped>) {
    let mut drafts: Vec<SkillDraft> = Vec::new();
    let mut dropped = Vec::new();
    for item in items {
        let (sessions, cited) = evidence.sessions(&item.evidence);
        let checked = check(item, ground, sessions).and_then(|(path, before)| {
            let name = item.name.trim();
            if drafts.iter().any(|draft| draft.name == name) {
                return Err(AWAITING_REVIEW);
            }
            let after = file_text(name, item.description.trim(), item.content.trim());
            match before.as_deref() == Some(after.as_str()) {
                true => Err(UNCHANGED),
                false => Ok(SkillDraft {
                    name: name.to_owned(),
                    description: item.description.trim().to_owned(),
                    content: item.content.trim().to_owned(),
                    sessions,
                    edit: LearningEdit {
                        target: SKILL_TARGET.to_owned(),
                        path: path.display().to_string(),
                        before,
                        after: Some(after),
                        evidence: serde_json::to_string(&cited).unwrap_or_default(),
                    },
                }),
            }
        });
        match checked {
            Ok(draft) => drafts.push(draft),
            Err(reason) => dropped.push(dropped_skill(&item.name, reason)),
        }
    }
    (drafts, dropped)
}

/// The file a draft writes and what it replaces, or why it cannot.
fn check(
    item: &SkillItem,
    ground: &SkillGround,
    sessions: usize,
) -> Result<(PathBuf, Option<String>), &'static str> {
    let (name, description, content) = (
        item.name.trim(),
        item.description.trim(),
        item.content.trim(),
    );
    if !valid_name(name) {
        return Err(BAD_SKILL_NAME);
    }
    if description.is_empty()
        || description.len() > MAX_DESCRIPTION_BYTES
        || description.contains(['\n', '\r'])
    {
        return Err(BAD_DESCRIPTION);
    }
    match () {
        _ if content.is_empty() => return Err(EMPTY),
        _ if content.len() > MAX_SKILL_BYTES => return Err(TOO_LONG),
        _ if redact_text(content) != content || redact_text(description) != description => {
            return Err(SECRET);
        }
        _ if sessions < SKILL_SESSIONS => return Err(FEW_SESSIONS),
        _ => {}
    }
    let (path, before) = match ground.drafted.get(name) {
        Some(drafted) if !drafted.shown => return Err(NOT_SHOWN),
        Some(drafted) => (drafted.path.clone(), Some(drafted.text.clone())),
        None if ground.taken.contains(name) => return Err(TAKEN),
        None => {
            let path = ground.dir.join(name).join(SKILL_FILE);
            if path.exists() {
                return Err(TAKEN);
            }
            (path, None)
        }
    };
    let key = path.display().to_string();
    match () {
        _ if ground.open.contains(&key) => Err(AWAITING_REVIEW),
        _ if before.is_none() && ground.rejected.contains(&key) => Err(REJECTED),
        _ => Ok((path, before)),
    }
}

/// Checks each reported removal against `ground`, the evidence it cites and
/// the run's `drafts`, and returns the edits that propose the removals that
/// stand. A removal that fails a check is dropped and the rest stand.
pub fn validate_removals(
    removals: &[SkillRemoval],
    drafts: &[SkillDraft],
    ground: &SkillGround,
    evidence: &Evidence,
) -> (Vec<LearningEdit>, Vec<Dropped>) {
    let mut edits: Vec<LearningEdit> = Vec::new();
    let mut dropped = Vec::new();
    for removal in removals {
        let name = removal.name.trim();
        let (sessions, cited) = evidence.sessions(&removal.evidence);
        let checked = check_removal(name, ground, sessions).and_then(|drafted| {
            let path = drafted.path.display().to_string();
            match drafts.iter().any(|draft| draft.name == name)
                || edits.iter().any(|edit| edit.path == path)
            {
                true => Err(AWAITING_REVIEW),
                false => Ok(LearningEdit {
                    target: SKILL_TARGET.to_owned(),
                    path,
                    before: Some(drafted.text.clone()),
                    after: None,
                    evidence: serde_json::to_string(&cited).unwrap_or_default(),
                }),
            }
        });
        match checked {
            Ok(edit) => edits.push(edit),
            Err(reason) => dropped.push(dropped_skill(&removal.name, reason)),
        }
    }
    (edits, dropped)
}

/// The skill an earlier draft wrote that a removal of `name` deletes, or why
/// it cannot.
fn check_removal<'a>(
    name: &str,
    ground: &'a SkillGround,
    sessions: usize,
) -> Result<&'a Drafted, &'static str> {
    if !valid_name(name) {
        return Err(BAD_SKILL_NAME);
    }
    if sessions < SKILL_SESSIONS {
        return Err(FEW_REMOVAL_SESSIONS);
    }
    let drafted = ground.drafted.get(name).ok_or(TAKEN)?;
    match () {
        _ if !drafted.shown => Err(NOT_SHOWN),
        _ if ground.open.contains(&drafted.path.display().to_string()) => Err(AWAITING_REVIEW),
        _ if ground.kept.contains(name) => Err(KEPT),
        _ => Ok(drafted),
    }
}

/// Leaves out, when `skill_candidate` is enforced, each draft the engine
/// judges no procedure at `routing_confidence`; advised, it only logs.
pub async fn screen(
    decisions: &Decisions,
    context: &DecisionContext,
    drafts: Vec<SkillDraft>,
) -> (Vec<SkillDraft>, Vec<Dropped>) {
    let below = 1.0 - decisions.config().thresholds.routing_confidence;
    let enforced = *decisions.mode(&DecisionFeature::SkillCandidate) == FeatureMode::Enforce;
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for draft in drafts {
        let procedure = Procedure {
            name: &draft.name,
            description: &draft.description,
            content: &draft.content,
            sessions: draft.sessions,
        };
        let probability = decisions.skill_candidate(procedure, context).await;
        let refused = probability.is_some_and(|probability| probability <= below);
        info!(skill = %draft.name, ?probability, refused, enforced, "skill draft judged");
        match refused && enforced {
            true => dropped.push(dropped_skill(&draft.name, NOT_A_PROCEDURE)),
            false => kept.push(draft),
        }
    }
    (kept, dropped)
}

/// Records the skill `edits` drafts and removals make as open proposals of
/// run `run_id`, numbered from `first_op`.
pub fn propose(
    learning: &LearningStore,
    run_id: i64,
    first_op: usize,
    edits: Vec<LearningEdit>,
) -> Result<(), SessionError> {
    let proposals: Vec<(i64, LearningEdit)> = edits
        .into_iter()
        .zip(first_op..)
        .map(|(edit, op)| (i64::try_from(op).unwrap_or(i64::MAX), edit))
        .collect();
    learning.propose(run_id, &proposals)
}

#[derive(Debug, Error)]
pub enum SkillError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// Writes the skill file the open draft of operation `op` of run `run_id`
/// proposed, or deletes the one its removal names, provided the file still
/// holds what the proposal was made from, and marks it accepted. False when
/// the file changed or the proposal is settled.
pub fn accept(learning: &LearningStore, run_id: i64, op: i64) -> Result<bool, SkillError> {
    learning.accept_with(run_id, op, |edits| {
        let [stored] = edits else {
            return Ok(false);
        };
        let edit = &stored.edit;
        Ok(replace(
            Path::new(&edit.path),
            edit.before.as_deref(),
            edit.after.as_deref(),
        )?)
    })
}

/// Puts back what an accepted draft replaced, provided the file still holds
/// what it wrote, or a skill an accepted removal deleted, provided its path
/// is still free.
pub fn revert(edit: &LearningEdit) -> Result<Reverted, StorageError> {
    Ok(
        match replace(
            Path::new(&edit.path),
            edit.after.as_deref(),
            edit.before.as_deref(),
        )? {
            true => Reverted::Reverted,
            false => Reverted::Changed,
        },
    )
}

/// Replaces the file at `path` with `new`, removing it and its emptied
/// directory for `None`, when it holds `expected`. False when it does not.
fn replace(path: &Path, expected: Option<&str>, new: Option<&str>) -> Result<bool, StorageError> {
    if read_optional(path)?.as_deref() != expected {
        return Ok(false);
    }
    match new {
        Some(text) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            atomic_write_permissions(path, text.as_bytes(), NEW_FILE_MODE)?;
        }
        None => {
            fs::remove_file(path)?;
            if let Some(parent) = path.parent()
                && let Err(error) = fs::remove_dir(parent)
            {
                warn!(dir = %parent.display(), %error, "skill directory left in place");
            }
        }
    }
    Ok(true)
}

/// The skill file a draft writes.
fn file_text(name: &str, description: &str, content: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\n{content}\n")
}

/// The name of the skill whose file is at `path`: its directory's.
fn skill_name(path: &Path) -> Option<String> {
    Some(path.parent()?.file_name()?.to_str()?.to_owned())
}

fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME_BYTES).contains(&name.len())
        && !name.starts_with(NAME_SEPARATOR)
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == NAME_SEPARATOR)
}

fn dropped_skill(name: &str, reason: &str) -> Dropped {
    Dropped {
        target: SKILL_TARGET.to_owned(),
        item: name.to_owned(),
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_storage::StateDir;
    use caudra_storage::history_search::{HistoryRef, HistoryStream};
    use caudra_storage::id::{ItemId, SessionId};
    use caudra_storage::learning::{DREAM, LEARN};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::learning::dream::{self, Place};
    use crate::memory::store::{MemoryError, MemoryStore, now_ms};

    const PROJECT: &str = "/work/project";
    const OWNER: &str = "owner";
    const LEASE_MS: i64 = 60_000;
    const NAME: &str = "release";
    const DESCRIPTION: &str = "Cut a release of the crate.";
    const STEPS: &str = "1. Bump the version.\n2. make changelog.\n3. make publish.";
    const PATCHED: &str = "1. Bump the version.\n2. make changelog.\n3. Tag it.\n4. make publish.";
    const HAND_WRITTEN: &str = "---\nname: release\ndescription: mine\n---\n\nMy steps.\n";
    const SECRET_STEP: &str = "Export OPENAI_API_KEY=sk-live-0123456789abcdefghijklmnop first.";
    const EDITED: &str = "edited by hand\n";
    const OTHER: &str = "deploy";

    struct Fixture {
        root: PathBuf,
        learning: LearningStore,
        memory: Arc<MemoryStore>,
        evidence: Evidence,
        cited: Vec<String>,
        _dir: TempDir,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("project");
        fs::create_dir(&root).unwrap();
        let state = StateDir::from_path(dir.path().join("state"));
        let learning = LearningStore::open(&state).unwrap();
        let memory = MemoryStore::for_cwd(&state, Path::new(PROJECT)).unwrap();
        let references: Vec<HistoryRef> = (0..SKILL_SESSIONS)
            .map(|_| HistoryRef {
                session: SessionId::generate(),
                stream: HistoryStream::Main,
                item: ItemId::generate(),
            })
            .collect();
        Fixture {
            root,
            learning,
            memory,
            cited: references.iter().map(ToString::to_string).collect(),
            evidence: Evidence::new(references),
            _dir: dir,
        }
    }

    impl Fixture {
        fn ground(&self) -> SkillGround {
            SkillGround::read(&self.learning, PROJECT, &self.root).unwrap()
        }

        fn item(&self, content: &str) -> SkillItem {
            SkillItem {
                name: NAME.to_owned(),
                description: DESCRIPTION.to_owned(),
                content: content.to_owned(),
                evidence: self.cited.clone(),
            }
        }

        /// Why `item` is refused, `None` when it is drafted.
        fn refusal(&self, item: &SkillItem) -> Option<String> {
            let (_, dropped) = validate(std::slice::from_ref(item), &self.ground(), &self.evidence);
            dropped.into_iter().next().map(|dropped| dropped.reason)
        }

        fn begin(&self, kind: &str) -> i64 {
            self.learning
                .begin(PROJECT, OWNER, now_ms(), LEASE_MS, 0, kind, None)
                .unwrap()
                .unwrap()
                .id
        }

        /// Proposes `content` as operation 0 of a run of its own.
        fn propose(&self, content: &str) -> (i64, SkillDraft) {
            let (mut drafts, dropped) =
                validate(&[self.item(content)], &self.ground(), &self.evidence);
            assert_eq!(dropped, Vec::new());
            let run = self.begin(LEARN);
            propose(&self.learning, run, 0, vec![drafts[0].edit.clone()]).unwrap();
            (run, drafts.remove(0))
        }

        /// Proposes and accepts a draft of the skill, and returns what it wrote.
        fn drafted(&self) -> String {
            let (run, draft) = self.propose(STEPS);
            assert!(super::accept(&self.learning, run, 0).unwrap());
            draft.edit.after.unwrap()
        }

        fn removal(&self) -> SkillRemoval {
            SkillRemoval {
                name: NAME.to_owned(),
                evidence: self.cited.clone(),
            }
        }

        /// Why `removal` is refused, `None` when it is proposed.
        fn removal_refusal(&self, removal: &SkillRemoval) -> Option<String> {
            let (_, dropped) = validate_removals(
                std::slice::from_ref(removal),
                &[],
                &self.ground(),
                &self.evidence,
            );
            dropped.into_iter().next().map(|dropped| dropped.reason)
        }

        /// Proposes removing the skill as operation 0 of a run of `kind`.
        fn propose_removal(&self, kind: &str) -> (i64, LearningEdit) {
            let (mut edits, dropped) =
                validate_removals(&[self.removal()], &[], &self.ground(), &self.evidence);
            assert_eq!(dropped, Vec::new());
            let run = self.begin(kind);
            propose(&self.learning, run, 0, edits.clone()).unwrap();
            (run, edits.remove(0))
        }

        fn store_for(&self) -> impl Fn(&Place) -> Result<Arc<MemoryStore>, MemoryError> + '_ {
            |_| Ok(Arc::clone(&self.memory))
        }

        fn skill_path(&self) -> PathBuf {
            project_skill_dir(&self.root).join(NAME).join(SKILL_FILE)
        }

        fn write_skill(&self, name: &str, text: &str) {
            let path = project_skill_dir(&self.root).join(name).join(SKILL_FILE);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    #[test_case(|item| item.evidence.truncate(SKILL_SESSIONS - 1) => FEW_SESSIONS ; "too_few_sessions")]
    #[test_case(|item| item.name = "Release Steps".to_owned() => BAD_SKILL_NAME ; "a_name_that_is_no_directory")]
    #[test_case(|item| item.name = "-release".to_owned() => BAD_SKILL_NAME ; "a_name_that_reads_as_a_flag")]
    #[test_case(|item| item.description = "Cut\na release".to_owned() => BAD_DESCRIPTION ; "a_description_over_two_lines")]
    #[test_case(|item| item.content = SECRET_STEP.to_owned() => SECRET ; "a_secret")]
    #[test_case(|item| item.content = "x".repeat(MAX_SKILL_BYTES + 1) => TOO_LONG ; "too_long")]
    fn a_bad_draft_is_refused(spoil: fn(&mut SkillItem)) -> String {
        let fixture = fixture();
        let mut item = fixture.item(STEPS);
        spoil(&mut item);
        fixture.refusal(&item).unwrap()
    }

    #[test]
    fn a_draft_never_takes_the_name_of_a_skill_it_did_not_write() {
        let fixture = fixture();
        fixture.write_skill(NAME, HAND_WRITTEN);

        assert_eq!(
            fixture.refusal(&fixture.item(STEPS)).as_deref(),
            Some(TAKEN)
        );
    }

    /// A draft is only a proposal: nothing reaches the skills directory until
    /// it is accepted, accepting writes exactly the draft, and rejecting
    /// writes nothing and keeps the draft from coming back.
    #[test_case(true ; "accepted")]
    #[test_case(false ; "rejected")]
    fn a_draft_is_written_only_once_accepted(accept: bool) {
        let fixture = fixture();
        let (run, draft) = fixture.propose(STEPS);
        assert!(!fixture.skill_path().exists());
        assert!(!project_skill_dir(&fixture.root).exists());
        assert_eq!(
            fixture.refusal(&fixture.item(STEPS)).as_deref(),
            Some(AWAITING_REVIEW)
        );

        let settled = match accept {
            true => super::accept(&fixture.learning, run, 0).unwrap(),
            false => fixture.learning.reject(run, 0).unwrap(),
        };

        assert!(settled);
        let written = read_optional(&fixture.skill_path()).unwrap();
        match accept {
            true => {
                assert_eq!(written, draft.edit.after);
                assert_eq!(written, Some(file_text(NAME, DESCRIPTION, STEPS)));
            }
            false => {
                assert_eq!(written, None);
                assert!(!project_skill_dir(&fixture.root).exists());
                assert_eq!(
                    fixture.refusal(&fixture.item(STEPS)).as_deref(),
                    Some(REJECTED)
                );
            }
        }
    }

    /// A draft named like a skill an accepted draft wrote proposes a patch of
    /// it, and is refused when it changes nothing.
    #[test]
    fn a_later_draft_patches_the_skill_a_draft_wrote() {
        let fixture = fixture();
        let (run, first) = fixture.propose(STEPS);
        assert!(super::accept(&fixture.learning, run, 0).unwrap());
        assert_eq!(
            fixture.refusal(&fixture.item(STEPS)).as_deref(),
            Some(UNCHANGED)
        );
        assert!(fixture.ground().section().contains(STEPS));

        let (run, patch) = fixture.propose(PATCHED);
        assert_eq!(patch.edit.before, first.edit.after);
        assert_eq!(patch.edit.path, first.edit.path);
        assert!(super::accept(&fixture.learning, run, 0).unwrap());

        assert_eq!(
            read_optional(&fixture.skill_path()).unwrap(),
            patch.edit.after
        );
    }

    /// Accepting a draft whose file someone else wrote since leaves the file
    /// alone and the draft open.
    #[test]
    fn an_accept_leaves_a_file_written_since_alone() {
        let fixture = fixture();
        let (run, _) = fixture.propose(STEPS);
        fixture.write_skill(NAME, HAND_WRITTEN);

        assert!(!super::accept(&fixture.learning, run, 0).unwrap());

        assert_eq!(
            fs::read_to_string(fixture.skill_path()).unwrap(),
            HAND_WRITTEN
        );
        let edits = fixture.learning.edits(run).unwrap();
        assert_eq!(edits[0].proposal, Some(Proposal::Open));
    }

    #[test_case(false => (Reverted::Reverted, None) ; "an_untouched_skill_goes")]
    #[test_case(true => (Reverted::Changed, Some(EDITED.to_owned())) ; "an_edited_skill_stays")]
    fn reverting_an_accepted_draft(edited: bool) -> (Reverted, Option<String>) {
        let fixture = fixture();
        let (run, draft) = fixture.propose(STEPS);
        assert!(super::accept(&fixture.learning, run, 0).unwrap());
        if edited {
            fs::write(fixture.skill_path(), EDITED).unwrap();
        }

        let reverted = revert(&draft.edit).unwrap();

        (reverted, read_optional(&fixture.skill_path()).unwrap())
    }

    /// A removal is only a proposal: the skill stays until it is accepted,
    /// accepting deletes exactly that skill, and rejecting deletes nothing
    /// and keeps the removal from coming back while the skill reads the same.
    #[test_case(true ; "accepted")]
    #[test_case(false ; "rejected")]
    fn a_removal_deletes_only_once_accepted(accept: bool) {
        let fixture = fixture();
        let written = fixture.drafted();
        fixture.write_skill(OTHER, HAND_WRITTEN);
        let (run, removal) = fixture.propose_removal(LEARN);
        assert_eq!(removal.before.as_deref(), Some(written.as_str()));
        assert_eq!(removal.after, None);
        assert_eq!(
            read_optional(&fixture.skill_path()).unwrap().as_deref(),
            Some(written.as_str())
        );
        assert_eq!(
            fixture.removal_refusal(&fixture.removal()).as_deref(),
            Some(AWAITING_REVIEW)
        );
        assert_eq!(
            fixture.refusal(&fixture.item(PATCHED)).as_deref(),
            Some(AWAITING_REVIEW)
        );

        let settled = match accept {
            true => super::accept(&fixture.learning, run, 0).unwrap(),
            false => fixture.learning.reject(run, 0).unwrap(),
        };

        assert!(settled);
        let other = project_skill_dir(&fixture.root)
            .join(OTHER)
            .join(SKILL_FILE);
        assert_eq!(fs::read_to_string(other).unwrap(), HAND_WRITTEN);
        match accept {
            true => {
                assert!(!fixture.skill_path().parent().unwrap().exists());
                assert_eq!(
                    fixture.removal_refusal(&fixture.removal()).as_deref(),
                    Some(TAKEN)
                );
            }
            false => {
                assert_eq!(read_optional(&fixture.skill_path()).unwrap(), Some(written));
                assert_eq!(
                    fixture.removal_refusal(&fixture.removal()).as_deref(),
                    Some(KEPT)
                );
            }
        }
    }

    /// Accepting a removal of a skill someone edited since leaves the file
    /// alone and the removal open.
    #[test]
    fn a_removal_leaves_a_skill_edited_since_alone() {
        let fixture = fixture();
        fixture.drafted();
        let (run, _) = fixture.propose_removal(LEARN);
        fs::write(fixture.skill_path(), EDITED).unwrap();

        assert!(!super::accept(&fixture.learning, run, 0).unwrap());

        assert_eq!(fs::read_to_string(fixture.skill_path()).unwrap(), EDITED);
        let edits = fixture.learning.edits(run).unwrap();
        assert_eq!(edits[0].proposal, Some(Proposal::Open));
    }

    #[test_case(|fixture, _| fixture.write_skill(NAME, HAND_WRITTEN) => TAKEN ; "a_skill_no_draft_wrote")]
    #[test_case(|_, _| {} => TAKEN ; "a_skill_that_is_not_there")]
    #[test_case(|fixture, removal| { fixture.drafted(); removal.evidence.truncate(SKILL_SESSIONS - 1); } => FEW_REMOVAL_SESSIONS ; "too_few_sessions")]
    fn a_bad_removal_is_dropped(prepare: fn(&Fixture, &mut SkillRemoval)) -> String {
        let fixture = fixture();
        let mut removal = fixture.removal();
        prepare(&fixture, &mut removal);
        fixture.removal_refusal(&removal).unwrap()
    }

    /// `u` on an accepted removal puts the skill back while its path is free.
    #[test_case(false => (Reverted::Reverted, true) ; "a_free_path_gets_the_skill_back")]
    #[test_case(true => (Reverted::Changed, false) ; "a_taken_path_stays_as_it_is")]
    fn undoing_an_accepted_removal(taken: bool) -> (Reverted, bool) {
        let fixture = fixture();
        let written = fixture.drafted();
        let (run, _) = fixture.propose_removal(LEARN);
        assert!(super::accept(&fixture.learning, run, 0).unwrap());
        if taken {
            fixture.write_skill(NAME, HAND_WRITTEN);
        }

        let reverted = dream::revert_op(
            &fixture.learning,
            run,
            0,
            &fixture.root,
            &fixture.store_for(),
        )
        .unwrap();

        let now = read_optional(&fixture.skill_path()).unwrap();
        let expected = if taken {
            HAND_WRITTEN
        } else {
            written.as_str()
        };
        assert_eq!(now.as_deref(), Some(expected));
        (
            reverted,
            fixture.learning.edits(run).unwrap()[0]
                .reverted_ms
                .is_some(),
        )
    }

    /// `U` undoes a dream's notes and leaves the skills it removed removed.
    #[test]
    fn undoing_a_whole_dream_leaves_its_removal_alone() {
        let fixture = fixture();
        fixture.drafted();
        let (run, _) = fixture.propose_removal(DREAM);
        assert!(dream::accept_op(&fixture.learning, run, 0, &fixture.store_for()).unwrap());

        dream::revert_run(&fixture.learning, run, &fixture.root, &fixture.store_for()).unwrap();

        assert!(!fixture.skill_path().exists());
        assert!(fixture.learning.edits(run).unwrap()[0].standing());
    }
}
