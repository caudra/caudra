//! What Caudra does with a learner's report: checks every item against the
//! rules a model cannot be trusted to keep, applies what passes, and records
//! each change so it can be reverted. The model never writes a file.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock};

use caudra_config::LearningTarget;
use caudra_storage::StateDir;
use caudra_storage::history_search::HistoryRef;
use caudra_storage::id::SessionId;
use caudra_storage::learning::LearningEdit;
use caudra_storage::memory_collections::{Collection, GLOBAL_DIR};
use caudra_storage::memory_journal::{EntryOrigin, Provenance};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use super::dream::Place;
use super::problem;
use super::skills::{self, SKILL_TARGET, SkillItem, SkillRemoval};
use super::targets::{
    BLOCK_CLOSE, BLOCK_OPEN, InstructionFile, MAX_BULLET_BYTES, MAX_BULLETS, Written, bullets,
    ensure_ignored,
};
use crate::memory::global::GlobalStore;
use crate::memory::store::{MemoryError, MemoryStore, journal_body, note_name};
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
pub const GLOBAL_EXISTS: &str = "would rewrite a global note the learner cannot read";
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
                        "scope": {"type": "string", "enum": ["project", "global"]},
                    },
                    "required": ["name", "content", "evidence"],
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
    #[serde(default)]
    pub scope: NoteScope,
}

/// Where a learned note goes: the project's memory, or the global collection
/// the project writes to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteScope {
    #[default]
    Project,
    Global,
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
        Self {
            target: target.as_str().to_owned(),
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
    pub scope: NoteScope,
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
/// not a target, and the names of the live notes in the collection global
/// notes go to, `None` when the learner may not write there. A global note
/// only adds: the learner cannot read the collection, so it never rewrites
/// one of its notes. An invalid item is dropped and the rest stand.
pub fn validate(
    report: &Report,
    files: &[InstructionFile],
    notes: Option<&HashSet<String>>,
    global_notes: Option<&HashSet<String>>,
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
    for note in &report.memory {
        let (target, existing) = match note.scope {
            NoteScope::Project => (LearningTarget::Memory, notes),
            NoteScope::Global => (LearningTarget::Global, global_notes),
        };
        let content = note.content.trim();
        let reason = match (existing, note_name(&note.name)) {
            (None, _) => Some(UNAVAILABLE),
            (_, Err(_)) => Some(BAD_NAME),
            // A project note named like a global one would be reverted there.
            (Some(existing), Ok(name)) => match note.scope {
                NoteScope::Project => global_note(&name).map(|_| BAD_NAME),
                NoteScope::Global => existing.contains(&name).then_some(GLOBAL_EXISTS),
            },
        }
        .or(match () {
            _ if content.is_empty() => Some(EMPTY),
            _ if content.len() > MAX_NOTE_BYTES => Some(TOO_LONG),
            _ if redact_text(content) != content => Some(SECRET),
            _ => problem::check(content).err(),
        });
        plan.proposed += 1;
        let (sessions, cited) = evidence.sessions(&note.evidence);
        match reason.or((sessions == 0).then_some(NO_EVIDENCE)) {
            Some(reason) => plan.dropped.push(Dropped::new(target, &note.name, reason)),
            None => plan.notes.push(NotePlan {
                name: note.name.clone(),
                content: format!("{content}\n"),
                evidence: cited,
                scope: note.scope,
            }),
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
/// the learner was shown, each note through the journal as `run`'s, written
/// by `model` and citing its evidence, a global one into `global`'s. The local
/// file is kept out of version control before anything is written to it.
pub fn apply(
    plan: &Plan,
    files: &[InstructionFile],
    memory: Option<&MemoryStore>,
    global: Option<&GlobalStore>,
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
    for note in &plan.notes {
        let name = note_name(&note.name)?;
        let (memory, path) = match (note.scope, memory, global) {
            (NoteScope::Project, Some(memory), _) => (memory, name),
            (NoteScope::Global, _, Some(global)) => (
                &*global.store,
                format!("{}{GLOBAL_PATH_SEPARATOR}{name}", global.collection.scope()),
            ),
            _ => continue,
        };
        let before = note_body(memory, &note.name)?;
        let provenance = Provenance {
            model: (!model.is_empty()).then(|| model.to_owned()),
            evidence: note.evidence.clone(),
        };
        if memory
            .write_with(
                &note.name,
                &note.content,
                &EntryOrigin::Learner(run),
                provenance,
            )?
            .is_none()
        {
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
    global_dir: Option<&Path>,
) -> Result<Arc<MemoryStore>, MemoryError> {
    Place::locate(path).0.store(state, cwd, global_dir)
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

    use caudra_storage::history_search::HistoryStream;
    use caudra_storage::id::ItemId;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::learning::targets::target_path;
    use crate::memory::store::collection_dir;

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
    const GLOBAL_SCOPE: &str = "global/work";
    const GLOBAL_LOOKALIKE: &str = "global/work/testing.md";
    const PROJECT: &str = "/work/project";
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
                scope: NoteScope::Project,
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

    #[test]
    fn a_global_note_is_written_into_the_collection_and_reverted_away() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let collection = Collection::new(COLLECTION).unwrap();
        let global = GlobalStore {
            store: MemoryStore::global(&state, &collection, None).unwrap(),
            collection: collection.clone(),
        };
        let (evidence, refs) = evidence();
        let report = Report {
            memory: vec![NoteItem {
                scope: NoteScope::Global,
                ..note(NOTE, refs)
            }],
            ..Report::default()
        };
        let plan = validate(&report, &[], None, Some(&HashSet::new()), &evidence);

        let applied = apply(&plan, &[], None, Some(&global), 7, MODEL).unwrap();

        let file = collection_dir(&state, &collection, None).join(NOTE);
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("{NOTE_BODY}\n"));
        let entries = global.store.journal().current(GLOBAL_SCOPE).unwrap();
        assert_eq!(entries[0].meta.origin, EntryOrigin::Learner(7));
        let edit = &applied.edits[0];
        let store = note_store(&edit.path, &state, Path::new(PROJECT), None).unwrap();
        assert_eq!(store.scope(), GLOBAL_SCOPE);
        let reverted = revert(edit, Some(&store), &EntryOrigin::External);
        assert_eq!(reverted.unwrap(), Reverted::Reverted);
        assert!(!file.exists());
        assert!(note_body(&global.store, NOTE).unwrap().is_none());
    }

    #[test_case(NoteScope::Global, OTHER_NOTE, true, None ; "a_new_global_note")]
    #[test_case(NoteScope::Global, OTHER_NOTE, false, Some(UNAVAILABLE) ; "global_notes_off")]
    #[test_case(NoteScope::Global, NOTE, true, Some(GLOBAL_EXISTS) ; "a_global_note_that_exists")]
    #[test_case(NoteScope::Project, GLOBAL_LOOKALIKE, true, Some(BAD_NAME) ; "a_project_note_named_like_a_global_one")]
    fn a_global_note_only_adds_where_it_may(
        scope: NoteScope,
        name: &str,
        enabled: bool,
        dropped: Option<&str>,
    ) {
        let (evidence, refs) = evidence();
        let report = Report {
            memory: vec![NoteItem {
                scope,
                ..note(name, refs)
            }],
            ..Report::default()
        };
        let existing = HashSet::from([NOTE.to_owned()]);

        let plan = validate(
            &report,
            &[],
            Some(&HashSet::new()),
            enabled.then_some(&existing),
            &evidence,
        );

        let reasons: Vec<&str> = plan
            .dropped
            .iter()
            .map(|item| item.reason.as_str())
            .collect();
        assert_eq!(reasons, Vec::from_iter(dropped));
    }

    fn note(name: &str, evidence: Vec<String>) -> NoteItem {
        NoteItem {
            name: name.to_owned(),
            content: NOTE_BODY.to_owned(),
            evidence,
            scope: NoteScope::Project,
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
