use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use caudra_config::LearningTarget;
use caudra_config::spaces::SpaceContext;
use caudra_providers::model::Model;
use caudra_storage::memory_collections::DEFAULT_COLLECTION;
use caudra_storage::spaces::ItemKind;

use crate::command::find_project_ancestor_dirs;
use crate::learning::targets;
use crate::permissions::readable;
use crate::prompt::profile::SystemPromptProfile;
use crate::template::Vars;

/// Ranked by precedence: each directory contributes the first one it has.
pub(crate) const INSTRUCTION_FILES: &[&str] = &[
    "AGENTS.md",
    "CLAUDE.md",
    ".github/copilot-instructions.md",
    "COPILOT.md",
    ".cursorrules",
    ".windsurfrules",
    ".clinerules",
    "CONVENTIONS.md",
    "GEMINI.md",
    "CODING_AGENT.md",
];

/// Personal, per-project, and gitignored by convention. It never competes with
/// the ranked files; it is layered on top of whichever one a directory supplies.
pub(crate) const LOCAL_INSTRUCTION_FILE: &str = "AGENTS.local.md";
/// The drift diff spans every instruction file at once, so it names the section
/// of the system prompt it patches rather than any one path.
const INSTRUCTIONS_DISPLAY_PATH: &str = "instructions";

#[derive(Clone, Default)]
pub struct LoadedInstructions(Arc<Mutex<HashSet<PathBuf>>>);

impl LoadedInstructions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn contains_or_insert(&self, path: PathBuf) -> bool {
        let mut set = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !set.insert(path)
    }
}

#[derive(Clone, Default)]
pub struct Instructions {
    pub text: String,
    pub loaded: LoadedInstructions,
    /// The files the text leaves out, whole or in part, because the space may
    /// not read them.
    withheld: HashSet<PathBuf>,
}

pub fn is_instruction_file(name: &str) -> bool {
    name == LOCAL_INSTRUCTION_FILE
        || INSTRUCTION_FILES
            .iter()
            .any(|f| *f == name || Path::new(f).file_name().is_some_and(|n| n == name))
}

/// `memory` is the memory view the session froze, see
/// [`MemoryBaseline`](crate::memory::baseline::MemoryBaseline).
pub fn build_system_prompt(
    instructions: &str,
    slots: &crate::prompt::ResolvedSlots,
    tool_filter: &crate::tools::ToolFilter,
    profile: Option<&SystemPromptProfile>,
    memory: Option<&str>,
) -> String {
    crate::prompt::assemble_system(
        &slots.with_native_hints(tool_filter, memory),
        instructions,
        crate::prompt::STANDING_PROMPT,
        profile,
    )
}

/// Announced in the conversation rather than carried by the system prompt, so
/// that a date rollover or a model switch cannot re-cache the conversation.
pub fn environment_block(vars: &Vars, model: &Model) -> String {
    vars.apply(crate::prompt::ENVIRONMENT_PROMPT)
        .replace(crate::prompt::MODEL_SLOT, &model.spec())
}

/// The instruction snapshot the system prompt quotes, pinned.
///
/// Instruction files change while a session runs. Reloading them into the
/// system prompt would invalidate the whole cached prefix on every save, so the
/// baseline stays put and an edit reaches the model as a diff against it.
/// Compaction and conversation revert swap the transcript wholesale and have
/// already paid that cost, which is the one moment a fresh baseline is free.
#[derive(Clone, Default)]
pub struct InstructionBaseline {
    instructions: Instructions,
    epoch: u64,
    /// Whether the transcript's last word on the instructions is a diff. A file
    /// that is edited and then put back matches the baseline again, so without
    /// this the diff would stand uncorrected and the model would go on
    /// following a rule that no longer exists.
    drifted: bool,
}

impl InstructionBaseline {
    pub fn adopt(instructions: Instructions, epoch: u64) -> Self {
        Self {
            instructions,
            epoch,
            drifted: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.instructions.text
    }

    pub fn loaded(&self) -> &LoadedInstructions {
        &self.instructions.loaded
    }

    /// Whether the system prompt quotes a file that the space may no longer
    /// read, so a diff against it would quote it too.
    pub fn withdraws(&self, current: &Instructions) -> bool {
        !current.withheld.is_subset(&self.instructions.withheld)
    }

    /// `epoch` is the history epoch, which changes only when the conversation
    /// was replaced. Returns the reminder to announce: the current instructions
    /// while they differ from the baseline, a withdrawal on the turn they stop
    /// differing, and `None` once the transcript and disk agree.
    pub fn drift(&mut self, current: Instructions, epoch: u64) -> Option<String> {
        let swapped = epoch != std::mem::replace(&mut self.epoch, epoch);
        self.settle(current, swapped)
    }

    /// [`Self::drift`] for a turn whose request rebuilds the cached prefix
    /// anyway, which adopts `current` whatever the epoch.
    pub fn rebase(&mut self, current: Instructions, epoch: u64) -> Option<String> {
        self.epoch = epoch;
        self.settle(current, true)
    }

    fn settle(&mut self, current: Instructions, adopt: bool) -> Option<String> {
        if adopt {
            self.instructions = current;
        } else if current.text != self.instructions.text {
            self.drifted = true;
            return Some(announcement(&self.instructions.text, &current.text));
        }
        // The system prompt matches disk, either because nothing changed or
        // because the baseline was just adopted. A diff the transcript still
        // shows has to be withdrawn or the model keeps following it.
        std::mem::take(&mut self.drifted)
            .then(|| crate::prompt::INSTRUCTIONS_RESTORED_PROMPT.to_owned())
    }
}

/// How a change to the files reaches a system prompt that cannot be rebuilt.
///
/// A diff is the cheap form and the honest one while the prompt quotes
/// something to patch. A session that started with no instruction files quotes
/// nothing, so the same diff would be the whole text with every line marked
/// added, patching a section that does not exist; those files arrive whole.
fn announcement(baseline: &str, current: &str) -> String {
    if baseline.is_empty() {
        return crate::prompt::INSTRUCTIONS_APPEARED_PROMPT
            .replace(crate::prompt::INSTRUCTIONS_SLOT, current.trim());
    }
    let diff = crate::diff::unified_text(
        baseline,
        current,
        &crate::diff::stat(baseline, current),
        INSTRUCTIONS_DISPLAY_PATH,
    );
    crate::prompt::INSTRUCTIONS_CHANGED_PROMPT.replace(crate::prompt::DIFF_SLOT, &diff)
}

fn read_instruction(
    path: &Path,
    loaded: &LoadedInstructions,
    open: impl FnOnce(&Path) -> bool,
) -> Option<(PathBuf, String)> {
    let canonical = path.canonicalize().ok()?;
    if !open(&canonical) || loaded.contains_or_insert(canonical.clone()) {
        return None;
    }
    let content = fs::read_to_string(&canonical).ok()?;
    Some((canonical, content))
}

/// Where a set of instructions came from. Rendered as an attribute rather than
/// three tag names: the scope is data, and one tag keeps the drift diff and any
/// future parsing simple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionScope {
    Project,
    Local,
    Global,
}

impl InstructionScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Local => "local",
            Self::Global => "global",
        }
    }
}

struct InstructionFile {
    scope: InstructionScope,
    path: PathBuf,
    content: String,
}

/// Delimited so the model can tell a project's instructions from Caudra's own,
/// and so a file that opens with a heading cannot read as a new prompt section.
fn render(files: Vec<InstructionFile>) -> String {
    let mut text = String::new();
    for file in files {
        text.push_str(&format!(
            "\n\n<instructions scope=\"{}\" path=\"{}\">\n{}\n</instructions>",
            file.scope.as_str(),
            file.path.display(),
            file.content.trim_end()
        ));
    }
    text
}

fn collect_instruction_files(
    cwd: &str,
    loaded: &LoadedInstructions,
    mut open: impl FnMut(&Path) -> bool,
) -> Vec<InstructionFile> {
    let mut out = Vec::new();

    let ancestor_dirs: Vec<_> = find_project_ancestor_dirs(Path::new(cwd)).collect();
    let has_git_root = ancestor_dirs.iter().any(|dir| dir.join(".git").exists());
    let project_dirs = if has_git_root {
        ancestor_dirs
    } else {
        ancestor_dirs.into_iter().take(1).collect()
    };

    // Load root instructions first so cwd instructions come last and override on conflicts.
    for dir in project_dirs.into_iter().rev() {
        for filename in INSTRUCTION_FILES {
            if let Some((path, content)) = read_instruction(&dir.join(filename), loaded, &mut open)
            {
                out.push(InstructionFile {
                    scope: InstructionScope::Project,
                    path,
                    content,
                });
                break;
            }
        }

        if let Some((path, content)) =
            read_instruction(&dir.join(LOCAL_INSTRUCTION_FILE), loaded, &mut open)
        {
            out.push(InstructionFile {
                scope: InstructionScope::Local,
                path,
                content,
            });
        }
    }

    out
}

/// The user's own file, which every space reads. It leaves out what Caudra
/// learned unless `learned`.
fn global_instruction_file(
    xdg_config: Option<&Path>,
    learned: bool,
    loaded: &LoadedInstructions,
) -> Option<InstructionFile> {
    let path = caudra_storage::paths::user_config_dir(xdg_config, "AGENTS.md")?;
    let (path, content) = read_instruction(&path, loaded, |_| true)?;
    let content = if learned {
        content
    } else {
        targets::InstructionFile {
            target: LearningTarget::Global,
            path: path.clone(),
            content: Some(content),
        }
        .rewritten(&[])
    };
    Some(InstructionFile {
        scope: InstructionScope::Global,
        path,
        content,
    })
}

/// Whether an agent of `space` reads what Caudra learned about the user
/// beside what the user wrote. It is kept with the `default` collection.
pub(crate) fn sees_learned_instructions(space: &SpaceContext) -> bool {
    space
        .current()
        .is_ok_and(|view| view.sees(ItemKind::Memory, DEFAULT_COLLECTION))
}

/// The instructions a session of `space` in `cwd` reads.
pub fn load_instruction_text(cwd: &str, space: &SpaceContext) -> String {
    load_instructions(cwd, space).text
}

/// [`load_instruction_text`], with the files it came from.
pub fn load_instructions(cwd: &str, space: &SpaceContext) -> Instructions {
    load_instructions_in(
        cwd,
        caudra_storage::paths::config_dir().ok().as_deref(),
        space,
    )
}

fn load_instructions_in(
    cwd: &str,
    xdg_config: Option<&Path>,
    space: &SpaceContext,
) -> Instructions {
    let loaded = LoadedInstructions::new();
    let mut withheld = HashSet::new();
    let may_read = readable(space, Path::new(cwd));
    let mut files = collect_instruction_files(cwd, &loaded, |file| {
        let open = may_read(file).is_ok();
        if !open {
            withheld.insert(file.to_path_buf());
        }
        open
    });
    let learned = sees_learned_instructions(space);
    if let Some(global) = global_instruction_file(xdg_config, learned, &loaded) {
        if !learned {
            withheld.insert(global.path.clone());
        }
        files.push(global);
    }
    Instructions {
        text: render(files),
        loaded,
        withheld,
    }
}

pub fn find_subdirectory_instructions(
    dir: &Path,
    cwd: &Path,
    loaded: &LoadedInstructions,
    space: &SpaceContext,
) -> Vec<(String, String)> {
    let Ok(cwd) = cwd.canonicalize() else {
        return Vec::new();
    };
    let Ok(dir) = dir.canonicalize() else {
        return Vec::new();
    };

    if !dir.starts_with(&cwd) || dir == cwd {
        return Vec::new();
    }

    let may_read = readable(space, &cwd);
    let mut results = Vec::new();
    let mut current = dir.as_path();
    while current != cwd {
        for filename in INSTRUCTION_FILES {
            if let Some((canonical, content)) =
                read_instruction(&current.join(filename), loaded, |file| {
                    may_read(file).is_ok()
                })
            {
                results.push((canonical.display().to_string(), content));
                break;
            }
        }
        current = match current.parent() {
            Some(p) => p,
            None => break,
        };
    }
    results
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::spaces::{Access, GENERAL};
    use test_case::test_case;

    use super::*;
    use crate::spaces::tests::Fixture;

    const PLAN_PATH: &str = ".caudra/plans/123.md";
    const BASELINE_TEXT: &str = "# Code guidelines\n";
    const EDITED_TEXT: &str = "# Code guidelines\nbe brief\n";
    const OTHER_TEXT: &str = "# Code guidelines\nbe thorough\n";
    const NO_INSTRUCTIONS: &str = "";
    const DIFF_ADDED_LINE: &str = "+ be brief";
    const EXPECTED_DRIFT_NOTICE: &str = "an edited instruction file should be announced";
    const EXPECTED_APPEARANCE_NOTICE: &str = "a created instruction file should be announced";
    const EPOCH: u64 = 7;

    fn system_prompt() -> String {
        build_system_prompt(
            "",
            &crate::prompt::ResolvedSlots::default(),
            &crate::tools::ToolFilter::All,
            None,
            None,
        )
    }

    /// The system block precedes every message in the cache prefix, so anything
    /// here that varies re-caches the whole conversation when it moves. Mode,
    /// date, and model all vary, so all three are announced instead.
    #[test_case(crate::prompt::PLAN_MODE_MARKER ; "plan_reminder_stays_out")]
    #[test_case(crate::prompt::BUILD_MODE_MARKER ; "build_reminder_stays_out")]
    #[test_case(PLAN_PATH ; "plan_path_stays_out")]
    #[test_case(crate::prompt::ENVIRONMENT_MARKER ; "environment_stays_out")]
    #[test_case("Working directory" ; "cwd_stays_out")]
    fn the_system_prompt_carries_nothing_that_varies(absent: &str) {
        assert!(!system_prompt().contains(absent));
    }

    #[test]
    fn the_environment_block_names_the_model_and_the_date() {
        let vars = Vars::new().set("{cwd}", "/tmp").set("{date}", "2026-09-09");
        let model = Model::from_spec("anthropic/claude-sonnet-4-20250514").unwrap();
        let block = environment_block(&vars, &model);
        assert!(block.contains(crate::prompt::ENVIRONMENT_MARKER));
        assert!(block.contains(&model.spec()));
        assert!(block.contains("2026-09-09"));
        assert!(!block.contains(crate::prompt::MODEL_SLOT));
    }

    const SCRATCH_SLOT: &str = "{scratch}";

    fn scratch_block() -> String {
        let model = Model::from_spec("anthropic/claude-sonnet-4-20250514").unwrap();
        environment_block(&crate::template::env_vars(), &model)
    }

    /// The model is told where temporary work goes, and told the real path:
    /// the block reads the same variable the shell inherits, so the two cannot
    /// disagree even when the redirect at startup failed.
    #[test]
    fn the_environment_block_names_the_scratch_directory() {
        let block = scratch_block();

        assert!(block.contains(&std::env::temp_dir().to_string_lossy().into_owned()));
        assert!(!block.contains(SCRATCH_SLOT));
    }

    #[test]
    fn the_system_prompt_explains_the_mode_protocol() {
        assert!(system_prompt().contains(crate::prompt::MODES_PROMPT.trim_end()));
    }

    /// Reminders arrive as user-role observations, so without this the tag is
    /// the only thing telling the model they are not the user talking.
    #[test]
    fn the_system_prompt_explains_the_reminder_contract() {
        assert!(system_prompt().contains(crate::prompt::REMINDERS_PROMPT.trim_end()));
    }

    #[test]
    fn after_instructions_slot_lands_between_instructions_and_plan() {
        use std::sync::Arc;
        const INSTR: &str = "Project instructions here";
        const EXTRA: &str = "MEMORY_EXTRA";
        let mut slots = crate::prompt::ResolvedSlots::default();
        slots.insert(
            crate::prompt::PromptId::System,
            crate::prompt::Slot::AfterInstructions,
            crate::prompt::SlotEntry {
                plugin: Arc::from("memory"),
                content: EXTRA.into(),
            },
        );
        let prompt = build_system_prompt(
            &format!("\n{INSTR}"),
            &slots,
            &crate::tools::ToolFilter::All,
            None,
            None,
        );
        let positions =
            [INSTR, EXTRA, crate::prompt::MODES_PROMPT.trim()].map(|n| prompt.find(n).unwrap());
        assert!(
            positions.is_sorted(),
            "expected order instructions < slot extra < mode section, got {positions:?}"
        );
    }

    fn load_in(cwd: &Path, xdg_config: Option<&Path>) -> Instructions {
        let space = SpaceContext::detached();
        load_instructions_in(cwd.to_str().unwrap(), xdg_config, &space)
    }

    fn find_below(dir: &Path, cwd: &Path, loaded: &LoadedInstructions) -> Vec<(String, String)> {
        find_subdirectory_instructions(dir, cwd, loaded, &SpaceContext::detached())
    }

    #[test_case("AGENTS.md",                true  ; "direct_match")]
    #[test_case("CLAUDE.md",                true  ; "claude_md")]
    #[test_case("copilot-instructions.md",  true  ; "nested_path_filename")]
    #[test_case(".cursorrules",             true  ; "dotfile")]
    #[test_case("AGENTS.local.md",          true  ; "local_instruction_file")]
    #[test_case("random.md",                false ; "unrelated_file")]
    #[test_case("not-AGENTS.md",            false ; "partial_match")]
    fn is_instruction_file_cases(name: &str, expected: bool) {
        assert_eq!(is_instruction_file(name), expected);
    }

    #[test]
    fn load_instructions_merges_project_and_local() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("AGENTS.md"), "team rules").unwrap();
        fs::write(dir.path().join("AGENTS.local.md"), "my preferences").unwrap();

        let text = &load_in(dir.path(), None).text;
        assert!(text.contains("team rules"));
        assert!(text.contains("my preferences"));
        assert!(
            text.find("team rules").unwrap() < text.find("my preferences").unwrap(),
            "project instructions should come before local instructions"
        );
    }

    /// Unlabelled instructions read as another section of Caudra's own prompt,
    /// and a file that opens with a heading can shadow one. The tags scope them.
    #[test_case(InstructionScope::Project, "AGENTS.md" ; "project")]
    #[test_case(InstructionScope::Local, "AGENTS.local.md" ; "local")]
    fn instruction_files_are_delimited_by_scope_and_path(scope: InstructionScope, file: &str) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(file), "# Code guidelines\nbe brief\n").unwrap();
        let path = dir.path().join(file).canonicalize().unwrap();

        let text = load_in(dir.path(), None).text;
        assert_eq!(
            text.trim(),
            format!(
                "<instructions scope=\"{}\" path=\"{}\">\n# Code guidelines\nbe brief\n</instructions>",
                scope.as_str(),
                path.display()
            )
        );
    }

    fn baseline_of(text: &str) -> InstructionBaseline {
        InstructionBaseline::adopt(
            Instructions {
                text: text.into(),
                ..Instructions::default()
            },
            EPOCH,
        )
    }

    fn instructions_of(text: &str) -> Instructions {
        Instructions {
            text: text.into(),
            ..Instructions::default()
        }
    }

    #[test]
    fn an_unchanged_instruction_file_says_nothing() {
        assert!(
            baseline_of(BASELINE_TEXT)
                .drift(instructions_of(BASELINE_TEXT), EPOCH)
                .is_none()
        );
    }

    /// The point of the whole exercise: the system prompt keeps quoting the old
    /// text, so the change has to arrive as a diff against it.
    #[test]
    fn an_edited_instruction_file_is_announced_as_a_diff() {
        let mut baseline = baseline_of(BASELINE_TEXT);
        let notice = baseline
            .drift(instructions_of(EDITED_TEXT), EPOCH)
            .expect(EXPECTED_DRIFT_NOTICE);

        assert!(notice.contains(crate::prompt::INSTRUCTIONS_CHANGED_MARKER));
        assert!(notice.contains(DIFF_ADDED_LINE));
        assert!(!notice.contains(crate::prompt::DIFF_SLOT));
        assert_eq!(
            baseline.text(),
            BASELINE_TEXT,
            "the baseline is what the system prompt still carries"
        );
    }

    /// Replacing the conversation has already cost the prefix cache, so that is
    /// the one moment the system prompt can be rewritten for free.
    #[test]
    fn a_replaced_conversation_adopts_the_new_instructions_silently() {
        let mut baseline = baseline_of(BASELINE_TEXT);
        assert!(
            baseline
                .drift(instructions_of(EDITED_TEXT), EPOCH + 1)
                .is_none()
        );
        assert_eq!(baseline.text(), EDITED_TEXT);
    }

    /// The reminder is deduplicated against the transcript by exact text, so an
    /// unchanging file must not produce a new one on every turn.
    #[test]
    fn a_repeated_drift_notice_is_identical() {
        let mut baseline = baseline_of(BASELINE_TEXT);
        let first = baseline.drift(instructions_of(EDITED_TEXT), EPOCH);
        let second = baseline.drift(instructions_of(EDITED_TEXT), EPOCH);
        assert_eq!(first, second);
        assert!(first.is_some(), "{EXPECTED_DRIFT_NOTICE}");
    }

    /// The gap a "latest wins" rule cannot close: a file put back the way it
    /// was leaves no later block to supersede the diff, so the diff has to be
    /// withdrawn explicitly.
    #[test]
    fn a_reverted_instruction_file_withdraws_the_diff() {
        let mut baseline = baseline_of(BASELINE_TEXT);
        baseline
            .drift(instructions_of(EDITED_TEXT), EPOCH)
            .expect(EXPECTED_DRIFT_NOTICE);

        assert_eq!(
            baseline.drift(instructions_of(BASELINE_TEXT), EPOCH),
            Some(crate::prompt::INSTRUCTIONS_RESTORED_PROMPT.to_owned())
        );
        assert!(
            baseline
                .drift(instructions_of(BASELINE_TEXT), EPOCH)
                .is_none(),
            "the withdrawal is announced once, not on every quiet turn"
        );
    }

    /// Adopting a baseline rewrites the system prompt out from under a diff the
    /// transcript still shows, which leaves it just as stale as a revert does.
    #[test]
    fn an_adopted_baseline_withdraws_an_outstanding_diff() {
        let mut baseline = baseline_of(BASELINE_TEXT);
        baseline
            .drift(instructions_of(EDITED_TEXT), EPOCH)
            .expect(EXPECTED_DRIFT_NOTICE);

        assert_eq!(
            baseline.drift(instructions_of(OTHER_TEXT), EPOCH + 1),
            Some(crate::prompt::INSTRUCTIONS_RESTORED_PROMPT.to_owned())
        );
        assert_eq!(baseline.text(), OTHER_TEXT);
    }

    /// Both bodies have to be the same kind, or the generic supersession rule
    /// has nothing to match the withdrawal against and `standing_notice` keys
    /// them separately.
    #[test]
    fn the_withdrawal_is_the_same_kind_as_the_diff() {
        assert!(
            crate::prompt::INSTRUCTIONS_RESTORED_PROMPT
                .contains(crate::prompt::INSTRUCTIONS_CHANGED_MARKER)
        );
    }

    /// A swap that lands while the files are untouched must not leave the
    /// baseline looking stale, or the next real edit rewrites the system prompt
    /// against a cache that has since gone warm again.
    #[test]
    fn a_replacement_without_an_edit_still_settles_the_baseline() {
        let mut baseline = baseline_of(BASELINE_TEXT);
        assert!(
            baseline
                .drift(instructions_of(BASELINE_TEXT), EPOCH + 1)
                .is_none()
        );
        assert!(
            baseline
                .drift(instructions_of(EDITED_TEXT), EPOCH + 1)
                .is_some(),
            "{EXPECTED_DRIFT_NOTICE}"
        );
        assert_eq!(baseline.text(), BASELINE_TEXT);
    }

    #[test]
    fn rebasing_identical_text_adopts_the_current_loaded_sources() {
        let mut baseline = baseline_of(BASELINE_TEXT);
        let current = instructions_of(BASELINE_TEXT);
        let path = PathBuf::from(LOCAL_INSTRUCTION_FILE);
        assert!(!current.loaded.contains_or_insert(path.clone()));
        assert!(baseline.rebase(current, EPOCH + 1).is_none());
        assert!(baseline.loaded().contains_or_insert(path));
    }

    /// A session that began with no instruction files has nothing in its system
    /// prompt for a diff to patch, so the file that appears has to arrive as
    /// itself rather than as the same text with every line marked added.
    #[test]
    fn a_created_instruction_file_arrives_whole() {
        let mut baseline = baseline_of(NO_INSTRUCTIONS);
        let notice = baseline
            .drift(instructions_of(EDITED_TEXT), EPOCH)
            .expect(EXPECTED_APPEARANCE_NOTICE);

        assert!(notice.contains(crate::prompt::INSTRUCTIONS_CHANGED_MARKER));
        assert!(notice.contains(EDITED_TEXT.trim()));
        assert!(!notice.contains(crate::prompt::INSTRUCTIONS_SLOT));
        assert!(!notice.contains(DIFF_ADDED_LINE));
        assert!(!notice.contains(&format!("--- {INSTRUCTIONS_DISPLAY_PATH}")));
        assert_eq!(
            baseline.text(),
            NO_INSTRUCTIONS,
            "adopting the text would splice a section into the cached system prompt"
        );
    }

    /// The baseline stays empty after an appearance, so there is still nothing
    /// to diff against and every later edit is another whole copy.
    #[test]
    fn an_edit_after_an_appearance_resends_the_whole_text() {
        let mut baseline = baseline_of(NO_INSTRUCTIONS);
        baseline
            .drift(instructions_of(BASELINE_TEXT), EPOCH)
            .expect(EXPECTED_APPEARANCE_NOTICE);
        let notice = baseline
            .drift(instructions_of(EDITED_TEXT), EPOCH)
            .expect(EXPECTED_APPEARANCE_NOTICE);

        assert!(notice.contains(EDITED_TEXT.trim()));
        assert!(!notice.contains(DIFF_ADDED_LINE));
    }

    /// Deleting the file again leaves the announcement standing over rules that
    /// no longer exist, the same gap a reverted edit leaves.
    #[test]
    fn a_deleted_instruction_file_withdraws_the_announcement() {
        let mut baseline = baseline_of(NO_INSTRUCTIONS);
        baseline
            .drift(instructions_of(EDITED_TEXT), EPOCH)
            .expect(EXPECTED_APPEARANCE_NOTICE);

        assert_eq!(
            baseline.drift(instructions_of(NO_INSTRUCTIONS), EPOCH),
            Some(crate::prompt::INSTRUCTIONS_RESTORED_PROMPT.to_owned())
        );
        assert!(
            baseline
                .drift(instructions_of(NO_INSTRUCTIONS), EPOCH)
                .is_none(),
            "the withdrawal is announced once, not on every quiet turn"
        );
    }

    #[test]
    fn load_instructions_local_without_project() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("AGENTS.local.md"), "solo preferences").unwrap();
        assert!(load_in(dir.path(), None).text.contains("solo preferences"));
    }

    #[test]
    fn load_instructions_empty_when_no_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_in(dir.path(), None).text.is_empty());
    }

    #[test]
    fn load_instructions_empty_when_config_dir_has_no_global_file() {
        let cwd = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        assert!(load_in(cwd.path(), Some(config.path())).text.is_empty());
    }

    #[test]
    fn load_instructions_includes_the_global_config_file() {
        let cwd = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        fs::write(config.path().join("AGENTS.md"), "global rules").unwrap();

        let text = load_in(cwd.path(), Some(config.path())).text;
        assert!(text.contains("global rules"));
    }

    #[test_case(None, false ; "a_space_without_the_default_collection")]
    #[test_case(Some(Access::Read), true ; "a_space_that_reads_it")]
    fn learned_block_follows_the_default_collection(access: Option<Access>, shown: bool) {
        const WRITTEN: &str = "answer in English";
        const LEARNED: &str = "the user deploys on Fridays";
        let fixture = Fixture::new(DecidedBy::Operator);
        fixture.share(ItemKind::Memory, DEFAULT_COLLECTION, access);
        let config = tempfile::tempdir().unwrap();
        let file = targets::InstructionFile {
            target: LearningTarget::Global,
            path: config.path().join("AGENTS.md"),
            content: Some(WRITTEN.to_owned()),
        };
        fs::write(&file.path, file.rewritten(&[LEARNED.to_owned()])).unwrap();

        let cwd = fixture.cwd.to_str().unwrap();
        let space = fixture.context(fixture.other);
        let load = || load_instructions_in(cwd, Some(config.path()), &space);
        let read = load();

        assert!(read.text.contains(WRITTEN));
        assert_eq!(read.text.contains(LEARNED), shown);

        let prompt = InstructionBaseline::adopt(read, EPOCH);
        fixture.share(ItemKind::Memory, DEFAULT_COLLECTION, None);

        assert_eq!(prompt.withdraws(&load()), shown);
    }

    #[test]
    fn load_instructions_includes_parent_directory_instructions() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();

        let sub = dir.path().join("crates").join("a");
        fs::create_dir_all(&sub).unwrap();

        fs::write(dir.path().join("AGENTS.md"), "root rules").unwrap();
        fs::write(sub.join("AGENTS.md"), "crate rules").unwrap();

        let text = load_in(&sub, None).text;
        assert!(
            text.contains("crate rules"),
            "should load instructions from cwd"
        );
        assert!(
            text.contains("root rules"),
            "should load instructions from project root"
        );
        assert!(
            text.find("root rules").unwrap() < text.find("crate rules").unwrap(),
            "root instructions should come before closer instructions"
        );
    }

    #[test]
    fn find_subdirectory_instructions_discovers_agents_md() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("src").join("api");
        fs::create_dir_all(&sub).unwrap();
        fs::write(dir.path().join("src").join("AGENTS.md"), "api rules").unwrap();

        let loaded = LoadedInstructions::new();
        let results = find_below(&sub, dir.path(), &loaded);

        assert_eq!(results.len(), 1);
        assert!(results[0].0.ends_with("AGENTS.md"));
        assert_eq!(results[0].1, "api rules");
    }

    #[test]
    fn find_subdirectory_instructions_skips_root() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("AGENTS.md"), "root rules").unwrap();

        let loaded = LoadedInstructions::new();
        let from_root = find_below(dir.path(), dir.path(), &loaded);
        assert!(from_root.is_empty(), "should skip root-level directory");
    }

    #[test]
    fn find_subdirectory_instructions_skips_a_closed_folder() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let closed = fixture.others_inside();
        fs::write(closed.join("AGENTS.md"), "client rules").unwrap();

        let found = [fixture.home, GENERAL].map(|space| {
            let (loaded, space) = (LoadedInstructions::new(), fixture.context(space));
            find_subdirectory_instructions(&closed, &fixture.cwd, &loaded, &space).len()
        });

        assert_eq!(found, [0, 1]);
    }

    #[test]
    fn find_subdirectory_instructions_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("src");
        fs::create_dir_all(&sub).unwrap();
        let agents_path = sub.join("AGENTS.md");
        fs::write(&agents_path, "rules").unwrap();

        let canonical = agents_path.canonicalize().unwrap();
        let loaded = LoadedInstructions::new();
        loaded.contains_or_insert(canonical);
        let pre_loaded = find_below(&sub, dir.path(), &loaded);
        assert!(pre_loaded.is_empty(), "should skip already-loaded files");

        let loaded = LoadedInstructions::new();
        let first = find_below(&sub, dir.path(), &loaded);
        let second = find_below(&sub, dir.path(), &loaded);
        assert_eq!(first.len(), 1);
        assert!(
            second.is_empty(),
            "should not return same file twice across calls"
        );
    }

    #[test]
    fn load_instructions_populates_loaded_set() {
        let dir = tempfile::tempdir().unwrap();
        let agents_path = dir.path().join("AGENTS.md");
        fs::write(&agents_path, "content").unwrap();

        let instr = load_in(dir.path(), None);
        assert!(
            instr
                .loaded
                .contains_or_insert(agents_path.canonicalize().unwrap())
        );
    }
}
