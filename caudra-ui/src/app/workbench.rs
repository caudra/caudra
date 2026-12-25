//! Caudra's own text in the workbench: the plan, the memory notes, and the
//! prompt draft.
//!
//! The plan and the notes live in the state directory rather than the project,
//! so they open under a name that says what they are, and the agent's writes
//! reach their tabs through its tool results, because the project's watch
//! never sees them. The prompt draft is no file at all:
//! the workbench holds it as a document and hands it back to the composer it
//! came from when saved.

use std::path::{Path, PathBuf};

use caudra_agent::ToolDoneEvent;
use caudra_agent::permissions::VerifiedLocalSourceLocator;
use caudra_agent::scratch;
use caudra_agent::tools::native::plan::{PlanTarget, PlanWriteResult};
use caudra_config::spaces::SpaceView;
use caudra_storage::id::SpaceId;
use caudra_storage::projects::project_document_dirs;
use caudra_storage::spaces::GENERAL;
use caudra_workbench::{DocumentKey, HostMount, TabLabel};

use super::tasks::MAIN_TASK_ID;
use super::{App, KeyFocus};
use crate::components::paste_editor::PasteEditorTarget;

const PLAN_TITLE: &str = "Plan";
const MEMORY_TITLE: &str = "Memory";
const PROMPT_TITLE: &str = "Prompt";
const PROMPT_KEY_PREFIX: &str = "prompt:";
const BTW_DRAFT_ID: &str = "btw";
pub(super) const FLASH_NO_PLAN: &str = "No plan file";
const PLAN_NOT_WRITTEN: &str = "The plan has not been written yet";
const PLAN_UNSAVED: &str = "The plan has unsaved edits: save them before implementing";
const LOCAL_SOURCE_OPEN: &str = "Close the local policy source first";
const DRAFT_OTHER_COMPOSER: &str = "This draft is for another chat: switch back to it to apply it";
const CONFIG_MOUNT: &str = "Config";
const PLANS_MOUNT: &str = "Plans";
const MEMORIES_MOUNT: &str = "Memories";
const SCRATCH_MOUNT: &str = "Scratch";
/// What the workbench's Caudra section was last worked out for: the session
/// files its plans, the directory keys its notes and the space its scratch
/// directory.
#[derive(PartialEq, Eq)]
pub(super) struct MountScope {
    session: String,
    cwd: String,
    space: SpaceId,
}

impl App {
    /// Whether the permission-source editor holds the workbench. Opening
    /// anything else would re-root it away from the policy file it was lent
    /// for, so the caller refuses and this says why.
    pub(super) fn workbench_lent(&mut self) -> bool {
        let lent = self.parked_workbench.is_some();
        if lent {
            self.flash(LOCAL_SOURCE_OPEN.into());
        }
        lent
    }

    /// `Ctrl+O`, `Ctrl+X o` and the plan form all land here. A plan still
    /// being drafted may not be written yet, which an external editor showed
    /// as an empty buffer: there is no file for the workbench to open.
    pub(super) fn open_plan(&mut self) {
        let Some(plan) = self.state.plan.path().map(Path::to_path_buf) else {
            self.flash(FLASH_NO_PLAN.into());
            return;
        };
        if !plan.is_file() {
            self.flash(PLAN_NOT_WRITTEN.into());
            return;
        }
        self.open_caudra_file(&plan, Some(plan_label(&plan)), false);
    }

    /// A note from `/memory` or a memory card, under its name within the notes
    /// directory rather than the path to it.
    pub(super) fn open_memory_note(&mut self, note: &Path) {
        self.open_local_note(note, false);
    }

    fn open_local_note(&mut self, note: &Path, preview: bool) {
        self.memory_inspector.close();
        let [_, notes] = project_document_dirs(&self.storage, Path::new(&self.state.session.cwd));
        let name = note
            .strip_prefix(&notes)
            .ok()
            .or_else(|| note.file_name().map(Path::new))
            .unwrap_or(note)
            .to_string_lossy()
            .into_owned();
        let label = TabLabel {
            status: format!("{MEMORY_TITLE} · {name}"),
            title: name,
        };
        self.open_caudra_file(note, Some(label), preview);
    }

    fn open_caudra_file(&mut self, path: &Path, label: Option<TabLabel>, preview: bool) {
        if self.workbench_lent() {
            return;
        }
        self.sync_workbench_theme();
        if !self.raise_workbench() {
            return;
        }
        self.workbench.open_host_file(path, label, preview);
    }

    /// A file the Caudra section asked for, opened as what it is: a policy
    /// file in the editor that checks it, the plan and the notes under their
    /// labels, and anything else as a file like any other.
    pub(super) fn open_caudra_path(&mut self, path: &Path, preview: bool) {
        if let Some(locator) = self.policy_source(path) {
            self.open_permission_source(locator);
            return;
        }
        if self.state.plan.path() == Some(path) {
            self.open_caudra_file(path, Some(plan_label(path)), preview);
            return;
        }
        let [_, notes] = project_document_dirs(&self.storage, Path::new(&self.state.session.cwd));
        match path.starts_with(&notes) {
            true => self.open_local_note(path, preview),
            false => self.open_caudra_file(path, None, preview),
        }
    }

    /// The verified policy file at `path`, which only the permission editor
    /// may change, so that what is written is checked before it takes effect.
    fn policy_source(&self, path: &Path) -> Option<VerifiedLocalSourceLocator> {
        self.permissions
            .active_policy()
            .into_iter()
            .filter_map(|policy| policy.verified_local_source_locator)
            .find(|locator| locator.path() == path)
    }

    /// Points the Caudra section at this session's own directories once they
    /// may have moved, and reports whether they did. Working them out walks
    /// the disk for the project's checkout, so the same scope is not asked
    /// twice. A lent workbench is the policy file's, which lists no others.
    pub(super) fn sync_workbench_mounts(&mut self) -> bool {
        if self.parked_workbench.is_some() {
            return false;
        }
        let scope = MountScope {
            session: self.state.session.id.to_string(),
            cwd: self.state.session.cwd.clone(),
            space: self
                .space
                .get()
                .map(SpaceView::space)
                .or(self.state.session.space())
                .unwrap_or(GENERAL),
        };
        if self.workbench_mounts.as_ref() == Some(&scope) {
            return false;
        }
        let mounts = self.caudra_mounts(scope.space);
        self.workbench.set_caudra_mounts(mounts);
        self.workbench_mounts = Some(scope);
        true
    }

    /// The config directory, then the session's plans and notes as plain
    /// folders, beside the scratch directory its tools were told to use.
    fn caudra_mounts(&self, space: SpaceId) -> Vec<HostMount> {
        let config = caudra_storage::paths::config_dir_path()
            .ok()
            .map(|root| mount(CONFIG_MOUNT, root, false));
        let [plans, notes] =
            project_document_dirs(&self.storage, Path::new(&self.state.session.cwd));
        let scratch = scratch::local_dir(space).map(|root| mount(SCRATCH_MOUNT, root, false));
        config
            .into_iter()
            .chain([
                mount(PLANS_MOUNT, plans, false),
                mount(MEMORIES_MOUNT, notes, false),
            ])
            .chain(scratch)
            .collect()
    }

    /// Opens the workbench the way `Ctrl+X w` opens it, stored layout and all,
    /// unless it is up already, and reports whether it is. A document never
    /// joins that layout, so a workbench opened for one alone would store an
    /// empty layout over the reader's tabs.
    fn raise_workbench(&mut self) -> bool {
        if !self.workbench.is_open() {
            self.toggle_workbench();
        }
        self.workbench.is_open()
    }

    /// `Ctrl+X e`: the composer's text in a workbench tab of its own, with
    /// room to write and a rendered view to read it back in. A draft left
    /// unsaved there is raised as it stands rather than written over.
    pub(super) fn open_prompt_draft(&mut self) {
        if self.workbench_lent() {
            return;
        }
        let Some(target) = self.active_input_target() else {
            return;
        };
        self.sync_workbench_theme();
        if !self.raise_workbench() {
            return;
        }
        let label = TabLabel {
            title: PROMPT_TITLE.to_owned(),
            status: format!("{PROMPT_TITLE} · {}", self.chats[self.active_chat].name),
        };
        let text = self.active_input_text();
        self.workbench
            .open_document(prompt_draft_key(&target), label, &text);
    }

    /// A saved draft goes to its composer. `close` is `Ctrl+X Enter`, which
    /// goes back to the composer as well.
    pub(super) fn save_document(&mut self, key: &DocumentKey, text: String, close: bool) {
        if !self.save_prompt_draft(key, text) {
            return;
        }
        self.workbench.document_saved(key);
        if close {
            self.close_permission_source();
            self.key_focus = KeyFocus::Composer;
        }
    }

    /// A saved draft lands only in the composer it was drafted from, the rule
    /// the paste editor keeps, so it never writes over another chat's prompt.
    fn save_prompt_draft(&mut self, key: &DocumentKey, text: String) -> bool {
        let drafted_here = self.drafted_here(key);
        match drafted_here {
            true => self.apply_prompt_draft(text),
            false => self.flash(DRAFT_OTHER_COMPOSER.into()),
        }
        drafted_here
    }

    /// `Ctrl+R` over a draft: its edits go for the composer's copy.
    pub(super) fn revert_document(&mut self, key: &DocumentKey) {
        if !self.drafted_here(key) {
            self.flash(DRAFT_OTHER_COMPOSER.into());
            return;
        }
        let text = self.active_input_text();
        self.workbench.revert_document(key, &text);
    }

    fn drafted_here(&self, key: &DocumentKey) -> bool {
        self.active_input_target()
            .is_some_and(|target| prompt_draft_key(&target) == *key)
    }

    /// Implementing reads the plan from where it is kept, so edits still in
    /// the workbench would be dropped without a word. Puts them back in front
    /// of the reader instead.
    pub(super) fn plan_unsaved(&mut self) -> bool {
        let workbench = self.bound_workbench();
        let unsaved = self
            .state
            .plan
            .path()
            .is_some_and(|plan| workbench.has_unsaved(plan));
        if unsaved {
            self.open_plan();
            self.flash(PLAN_UNSAVED.into());
        }
        unsaved
    }

    /// The plan and the memory notes live where the workbench's watch cannot
    /// see them change, so the call that wrote them is the only one that can
    /// say so.
    pub(super) fn reload_written(&mut self, done: &ToolDoneEvent) {
        let cwd = Path::new(&self.state.session.cwd);
        let written: Vec<PathBuf> = done.written_paths().map(|path| cwd.join(path)).collect();
        self.bound_workbench_mut()
            .reload_paths(written.iter().map(PathBuf::as_path));
    }

    /// The `plan` tool's writes skip `reload_written`, so this is what brings
    /// an open plan tab up to date.
    pub(super) fn reload_committed_plan(&mut self, plan: &PlanWriteResult) {
        let PlanTarget::Local(path) = plan.target();
        self.bound_workbench_mut()
            .replace_file(path, plan.content());
    }
}

fn plan_label(plan: &Path) -> TabLabel {
    let name = plan.file_name().unwrap_or_default().to_string_lossy();
    TabLabel {
        title: PLAN_TITLE.to_owned(),
        status: format!("{PLAN_TITLE} · {name}"),
    }
}

fn mount(label: &str, root: PathBuf, managed: bool) -> HostMount {
    HostMount {
        label: label.to_owned(),
        root,
        managed,
    }
}

/// Names the draft of one composer, so each chat keeps a draft of its own.
fn prompt_draft_key(target: &PasteEditorTarget) -> DocumentKey {
    let chat = match target {
        PasteEditorTarget::Main => MAIN_TASK_ID,
        PasteEditorTarget::Subagent(id) => id,
        PasteEditorTarget::Btw => BTW_DRAFT_ID,
    };
    DocumentKey(format!("{PROMPT_KEY_PREFIX}{chat}"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use caudra_agent::permissions::{
        PermissionManager, PluginRuleStore, VerifiedLocalSourceLocator,
    };
    use caudra_agent::tools::native::plan::{self, PlanTarget, PlanWriteResult};
    use caudra_agent::tools::{BATCH_TOOL_NAME, FILE_WRITE_TOOL_NAME, ToolEffect};
    use caudra_agent::{
        AgentEvent, BatchProgressEvent, BatchToolEntry, BatchToolStatus, SteeringQueueReceiver,
        TextOutput, ToolAccounting, ToolDoneEvent, ToolOutput, ToolStartEvent,
    };
    use caudra_config::{Effect, PermissionRule, PermissionsConfig, ToolKey};

    use caudra_storage::id::SpaceId;
    use caudra_storage::plans::PlanFile;
    use caudra_storage::projects::project_document_dirs;
    use caudra_storage::spaces::GENERAL;
    use caudra_workbench::{Layout as WorkbenchLayout, Workbench, keys as workbench_keys};
    use crossterm::event::KeyCode;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        CONFIG_MOUNT, DRAFT_OTHER_COMPOSER, FLASH_NO_PLAN, LOCAL_SOURCE_OPEN, MEMORIES_MOUNT,
        PLAN_NOT_WRITTEN, PLAN_UNSAVED, PLANS_MOUNT, SCRATCH_MOUNT,
    };

    use crate::app::tests::{
        agent_msg, focused_task_composer, press_chord, private_tempdir, rendered, test_app,
    };
    use crate::app::{App, KeyFocus, Mode, Msg, PlanState, PlanTrigger};
    use crate::components::keybindings::{Bind, key, leader};

    use crate::components::workbench::styles as workbench_styles;
    use crate::components::{Status, key as press};

    const PLAN_FILE: &str = "calm-otter.md";
    const PLAN_STATUS: &str = "Plan · calm-otter.md";
    const PLAN_STATUS_PREFIX: &str = "Plan · ";
    const PLAN_TEXT: &str = "# Plan\n";
    const REWRITTEN_PLAN: &str = "# Rewritten plan";
    const EARLIER_PLAN: &str = "# Earlier committed plan";
    const BATCH_PLAN_ID: &str = "batch-plan";
    const NOTE_FILE: &str = "arch.md";
    const NOTE_STATUS: &str = "Memory · arch.md";
    const EDIT: char = 'X';
    const PASTED: &str = "pasted";
    const TEMP_DIR: &str = "a temporary directory";
    const WRITTEN: &str = "a file on disk";
    const PLAN_NOT_OPENED: &str = "the plan did not open in the workbench";
    const NOT_LABELLED: &str = "the tab does not say what it is";
    const WRONG_FLASH: &str = "the status bar does not say why";
    const FORM_TOOK_KEYS: &str = "the plan form took keys meant for the workbench over it";
    const IMPLEMENTED_UNSAVED: &str = "implementing went ahead with edits still unsaved";
    const STALE_PLAN: &str = "the open plan missed the agent's rewrite";
    const SOURCE_REROOTED: &str = "opening the plan took the workbench from the policy source";
    const NOTE_NOT_OPENED: &str = "the note did not open in the workbench";
    const INSPECTOR_LEFT_UP: &str = "the inspector stayed up over the note it opened";
    const EMPHASIS_SOURCE: &str = "Keep **calm**";
    const EMPHASIS_RENDERED: &str = "Keep calm";
    const NOT_RENDERED: &str = "the plan is not painted the way the transcript paints Markdown";
    const TRANSCRIPT_TOGGLED: &str = "the chord reached the transcript behind the workbench";
    const DRAFT: &str = "first thought";
    const NEWER: &str = "second thought";
    const MAIN_DRAFT_STATUS: &str = "Prompt · Main";
    const DRAFT_NOT_OPENED: &str = "the edit chord did not open the prompt in the workbench";
    const NOT_APPLIED: &str = "the saved draft did not reach the composer it came from";
    const WRONG_COMPOSER: &str = "the draft reached a composer it was not drafted from";
    const LEFT_EARLY: &str = "saving the draft took the workbench down";
    const DRAFT_LOST: &str = "a draft the composer refused lost its unsaved edits";
    const STALE_DRAFT: &str = "the draft came back showing the wrong text";
    const NOT_RETURNED: &str = "sending the draft did not hand the keyboard back to the composer";
    const STORED_FILE: &str = "kept.rs";
    const LAYOUT_LOST: &str = "opening the draft lost the tabs the workbench had stored";
    const POLICY_SOURCE: &str = "policy.lua";
    const POLICY_TOOL: &str = "policy-test-shell";
    const POLICY_PLUGIN: &str = "policy-test-plugin";
    const CONFIG_FILE: &str = "caudra.toml";
    const POLICY_UNCHECKED: &str =
        "a verified policy file opened outside the editor that checks it";
    const OPENED_AS_SOMETHING_ELSE: &str = "a plain file opened under a label it does not have";
    const WRONG_MOUNTS: &str = "the Caudra section names the wrong directories";
    const MOUNTS_REREAD: &str = "the same scope worked its mounts out again";
    const SEND: Bind = Bind::from_workbench(workbench_keys::SEND_TO_COMPOSER);

    #[derive(Clone, Copy)]
    enum Draft {
        Absent,
        Unwritten,
        Written,
    }

    #[derive(Clone, Copy)]
    enum Composer {
        Main,
        Task,
    }

    /// `Ctrl+S` keeps the workbench up, and `Ctrl+X Enter` leaves it.
    #[derive(Clone, Copy)]
    enum Handback {
        Save,
        Send,
    }

    /// A project whose plan is kept beside it rather than in it, the way the
    /// state directory keeps it. The directories go when `_dirs` does, so a
    /// test binds it for as long as it reads the files.
    struct Planned {
        plan: PathBuf,
        app: App,
        _dirs: [TempDir; 2],
    }

    fn planned(draft: Draft) -> Planned {
        let project = private_tempdir();
        let state = private_tempdir();
        let plan = state.path().join(PLAN_FILE);
        let mut app = test_app();
        app.state.session_mut().cwd = project.path().to_string_lossy().into_owned();
        app.state.mode = Mode::Plan;
        app.state.applied_mode = Mode::Plan;
        app.state.plan = match draft {
            Draft::Absent => PlanState::None,
            Draft::Unwritten | Draft::Written => PlanState::Drafting(plan.clone()),
        };
        if let Draft::Written = draft {
            PlanFile::new(plan.clone())
                .unwrap()
                .write(PLAN_TEXT)
                .expect(WRITTEN);
            app.transition_plan(PlanTrigger::WriteDone);
        }
        Planned {
            plan,
            app,
            _dirs: [project, state],
        }
    }

    fn open_plan(app: &mut App) {
        app.update(Msg::Key(key::OPEN_EDITOR.to_key_event()));
    }

    fn save(app: &mut App) {
        app.update(Msg::Key(key::SAVE.to_key_event()));
    }

    /// A composer holding [`DRAFT`], in the main chat or in a task's, and the task's end of
    /// its steering queue, which keeps the task running.
    fn composing(composer: Composer) -> (App, Option<SteeringQueueReceiver>) {
        let (mut app, reader) = match composer {
            Composer::Main => (test_app(), None),
            Composer::Task => {
                let (app, _steer_tx, steer_rx) = focused_task_composer();
                (app, Some(steer_rx))
            }
        };
        app.active_input_box_mut().buffer.insert_text(DRAFT);
        (app, reader)
    }

    fn edit_draft(app: &mut App) {
        press_chord(app, leader::EDIT_INPUT);
        app.update(Msg::Key(press(KeyCode::Char(EDIT))));
    }

    fn edited() -> String {
        format!("{EDIT}{DRAFT}")
    }

    fn hand_back(app: &mut App, handback: Handback) {
        match handback {
            Handback::Save => save(app),
            Handback::Send => {
                press_chord(app, SEND);
            }
        }
    }

    fn focus_chat(app: &mut App, chat: usize) {
        app.active_chat = chat;
        app.sync_subagent_input_target();
    }

    fn done(tool: &str, annotation: Option<String>, written_paths: Vec<String>) -> Msg {
        agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
            id: "rewrite".into(),
            tool: tool.into(),
            output: ToolOutput::Plain("wrote plan".into()),
            is_error: false,
            annotation,
            written_path: None,
            written_paths,
            output_ref: None,
            output_limits: None,
            model_suffix: None,
            model_output: None,
            model_output_from_ref: false,
            documents: Vec::new(),
            accounting: ToolAccounting::default(),
        })))
    }

    fn wrote(path: &Path) -> Msg {
        let written = vec![path.to_string_lossy().into_owned()];
        done(FILE_WRITE_TOOL_NAME, None, written)
    }

    fn type_edit(app: &mut App) {
        app.update(Msg::Key(press(KeyCode::Char(EDIT))));
    }

    #[test_case(Draft::Absent, Some(FLASH_NO_PLAN) ; "no plan")]
    #[test_case(Draft::Unwritten, Some(PLAN_NOT_WRITTEN) ; "a plan not written yet")]
    #[test_case(Draft::Written, None ; "a written plan")]
    fn ctrl_o_opens_the_plan_in_the_workbench(draft: Draft, refusal: Option<&str>) {
        let Planned {
            plan,
            mut app,
            _dirs,
        } = planned(draft);

        open_plan(&mut app);

        assert_eq!(app.status_bar.flash_text(), refusal, "{WRONG_FLASH}");
        assert_eq!(
            app.workbench.is_open(),
            refusal.is_none(),
            "{PLAN_NOT_OPENED}"
        );
        if refusal.is_none() {
            assert_eq!(app.workbench.layout().tabs, [plan], "{PLAN_NOT_OPENED}");
            assert!(rendered(&mut app).contains(PLAN_STATUS), "{NOT_LABELLED}");
        }
    }

    #[test]
    fn the_plan_chord_opens_it_too() {
        let Planned {
            plan,
            mut app,
            _dirs,
        } = planned(Draft::Written);

        press_chord(&mut app, leader::PLAN_EDITOR);

        assert_eq!(app.workbench.layout().tabs, [plan], "{PLAN_NOT_OPENED}");
    }

    /// The form stays up behind the workbench, and used to answer first: Enter
    /// dismissed it, and every other key vanished into it.
    #[test]
    fn keys_over_the_plan_form_reach_the_workbench() {
        let Planned {
            plan,
            mut app,
            _dirs,
        } = planned(Draft::Written);
        open_plan(&mut app);

        app.update(Msg::Key(press(KeyCode::Char(EDIT))));
        app.update(Msg::Key(press(KeyCode::Enter)));
        app.update(Msg::Paste(PASTED.into()));
        save(&mut app);

        let saved = fs::read_to_string(&plan).expect(WRITTEN);
        assert_eq!(
            saved,
            format!("{EDIT}\n{PASTED}{PLAN_TEXT}"),
            "{FORM_TOOK_KEYS}"
        );
        assert!(app.state.plan.is_ready(), "{FORM_TOOK_KEYS}");
        assert_eq!(app.state.mode, Mode::Plan, "{FORM_TOOK_KEYS}");
        assert!(app.plan_form.is_visible(), "{FORM_TOOK_KEYS}");
    }

    #[test]
    fn implementing_waits_for_the_plan_to_be_saved() {
        let Planned {
            plan,
            mut app,
            _dirs,
        } = planned(Draft::Written);
        open_plan(&mut app);
        app.update(Msg::Key(press(KeyCode::Char(EDIT))));
        app.workbench.close();

        app.update(Msg::Key(press(KeyCode::Down)));
        app.update(Msg::Key(press(KeyCode::Down)));
        let actions = app.update(Msg::Key(press(KeyCode::Enter)));

        assert!(actions.is_empty(), "{IMPLEMENTED_UNSAVED}");
        assert_eq!(
            app.status_bar.flash_text(),
            Some(PLAN_UNSAVED),
            "{WRONG_FLASH}"
        );
        assert_eq!(app.state.mode, Mode::Plan, "{IMPLEMENTED_UNSAVED}");
        assert!(app.plan_form.is_visible(), "{IMPLEMENTED_UNSAVED}");
        assert!(app.workbench.has_unsaved(&plan), "{IMPLEMENTED_UNSAVED}");
        assert!(app.workbench.is_open(), "{PLAN_NOT_OPENED}");
    }

    #[test]
    fn an_agent_rewrite_reaches_the_open_plan() {
        let Planned {
            plan,
            mut app,
            _dirs,
        } = planned(Draft::Written);
        open_plan(&mut app);
        app.status = Status::Streaming;
        app.run_id = 1;

        fs::write(&plan, REWRITTEN_PLAN).expect(WRITTEN);
        app.update(wrote(&plan));

        assert!(rendered(&mut app).contains(REWRITTEN_PLAN), "{STALE_PLAN}");
    }

    /// Inside the workbench the chord belongs to the rendered view, so the
    /// transcript behind it keeps the view it had.
    #[test]
    fn the_view_chord_paints_the_plan_the_way_the_transcript_would() {
        let Planned {
            plan,
            mut app,
            _dirs,
        } = planned(Draft::Written);
        fs::write(&plan, EMPHASIS_SOURCE).expect(WRITTEN);
        open_plan(&mut app);
        let transcript = app.view;

        press_chord(&mut app, leader::VIEW_TOGGLE);

        let frame = rendered(&mut app);
        assert!(frame.contains(EMPHASIS_RENDERED), "{NOT_RENDERED}");
        assert!(!frame.contains(EMPHASIS_SOURCE), "{NOT_RENDERED}");
        assert_eq!(app.view, transcript, "{TRANSCRIPT_TOGGLED}");
    }

    #[test]
    fn the_plan_waits_for_the_policy_source_to_close() {
        let Planned { mut app, _dirs, .. } = planned(Draft::Written);
        app.parked_workbench = Some(Workbench::new(workbench_styles()));

        open_plan(&mut app);

        assert_eq!(
            app.status_bar.flash_text(),
            Some(LOCAL_SOURCE_OPEN),
            "{WRONG_FLASH}"
        );
        assert!(!app.workbench.is_open(), "{SOURCE_REROOTED}");
    }

    #[test]
    fn a_memory_note_opens_under_its_name_and_takes_the_inspector_down() {
        let project = TempDir::new().expect(TEMP_DIR);
        let notes = TempDir::new().expect(TEMP_DIR);
        let note = notes.path().join(NOTE_FILE);
        fs::write(&note, PLAN_TEXT).expect(WRITTEN);
        let mut app = test_app();
        app.state.session_mut().cwd = project.path().to_string_lossy().into_owned();
        app.memory_inspector.open(None, String::new(), true);

        app.open_memory_note(&note);

        assert!(!app.memory_inspector.is_open(), "{INSPECTOR_LEFT_UP}");
        assert_eq!(app.workbench.layout().tabs, [note], "{NOTE_NOT_OPENED}");
        assert!(rendered(&mut app).contains(NOTE_STATUS), "{NOT_LABELLED}");
    }

    #[test]
    fn the_edit_chord_opens_the_prompt_in_the_workbench() {
        let (mut app, _reader) = composing(Composer::Main);

        press_chord(&mut app, leader::EDIT_INPUT);

        assert!(app.workbench.is_open(), "{DRAFT_NOT_OPENED}");
        let frame = rendered(&mut app);
        assert!(frame.contains(DRAFT), "{DRAFT_NOT_OPENED}");
        assert!(frame.contains(MAIN_DRAFT_STATUS), "{NOT_LABELLED}");
    }

    /// The reader came from the transcript, so going back has to hand the
    /// keyboard to the composer rather than wherever it was before.
    #[test_case(Composer::Main, Handback::Save ; "saved in the main chat")]
    #[test_case(Composer::Task, Handback::Save ; "saved in a task")]
    #[test_case(Composer::Main, Handback::Send ; "sent in the main chat")]
    #[test_case(Composer::Task, Handback::Send ; "sent in a task")]
    fn a_saved_draft_reaches_its_composer(composer: Composer, handback: Handback) {
        let (mut app, _reader) = composing(composer);
        app.key_focus = KeyFocus::Transcript;
        edit_draft(&mut app);

        hand_back(&mut app, handback);

        assert_eq!(app.active_input_text(), edited(), "{NOT_APPLIED}");
        match handback {
            Handback::Save => assert!(app.workbench.is_open(), "{LEFT_EARLY}"),
            Handback::Send => {
                assert!(!app.workbench.is_open(), "{NOT_RETURNED}");
                assert_eq!(app.key_focus, KeyFocus::Composer, "{NOT_RETURNED}");
            }
        }
    }

    #[test]
    fn a_draft_waits_for_the_chat_it_came_from() {
        let (mut app, _reader) = composing(Composer::Task);
        let task = app.active_chat;
        edit_draft(&mut app);
        focus_chat(&mut app, 0);

        hand_back(&mut app, Handback::Send);

        assert_eq!(
            app.status_bar.flash_text(),
            Some(DRAFT_OTHER_COMPOSER),
            "{WRONG_FLASH}"
        );
        assert!(app.input_box.is_empty(), "{WRONG_COMPOSER}");
        assert!(app.workbench.is_open(), "{LEFT_EARLY}");

        focus_chat(&mut app, task);
        hand_back(&mut app, Handback::Save);

        assert_eq!(app.active_input_text(), edited(), "{DRAFT_LOST}");
    }

    /// Leaving the workbench forgets a clean draft, which the composer holds
    /// anyway, and keeps one with edits the composer has never seen.
    #[test_case(false ; "a clean draft follows the composer")]
    #[test_case(true ; "an unsaved draft keeps what was typed")]
    fn reopening_the_draft_shows_the_newest_text(unsaved: bool) {
        let (mut app, _reader) = composing(Composer::Main);
        match unsaved {
            true => edit_draft(&mut app),
            false => {
                press_chord(&mut app, leader::EDIT_INPUT);
            }
        }
        app.update(Msg::Key(press(KeyCode::Esc)));
        app.input_box.set_input(NEWER.into());

        press_chord(&mut app, leader::EDIT_INPUT);

        let (shown, hidden) = match unsaved {
            true => (edited(), NEWER),
            false => (NEWER.to_owned(), DRAFT),
        };
        let frame = rendered(&mut app);
        assert!(frame.contains(&shown), "{STALE_DRAFT}");
        assert!(!frame.contains(hidden), "{STALE_DRAFT}");
    }

    /// The draft is left out of the stored layout, so a workbench opened for
    /// it alone would go on to store a layout with no tabs in it.
    #[test]
    fn the_draft_opens_beside_the_stored_tabs() {
        let (mut app, _reader) = composing(Composer::Main);
        let cwd = PathBuf::from(&app.state.session.cwd);
        let kept = cwd.join(STORED_FILE);
        fs::write(&kept, PLAN_TEXT).expect(WRITTEN);
        let stored = WorkbenchLayout {
            tabs: vec![kept.clone()],
            ..WorkbenchLayout::default()
        };
        caudra_storage::workbench::persist(&app.storage, &cwd, &stored);

        press_chord(&mut app, leader::EDIT_INPUT);

        assert!(rendered(&mut app).contains(DRAFT), "{DRAFT_NOT_OPENED}");
        assert_eq!(app.workbench.layout().tabs, [kept], "{LAYOUT_LOST}");
    }

    #[test_case(false; "clean")]
    #[test_case(true; "unsaved")]
    fn native_local_plan_refresh_uses_committed_content_without_file_read(unsaved: bool) {
        let Planned {
            plan: path,
            mut app,
            _dirs,
        } = planned(Draft::Written);
        open_plan(&mut app);
        if unsaved {
            type_edit(&mut app);
        }
        let written = PlanWriteResult::new(PlanTarget::Local(path.clone()), REWRITTEN_PLAN.into());
        fs::remove_file(&path).unwrap();
        app.status = Status::Streaming;
        app.run_id = 1;
        let mut completed = ToolDoneEvent::error(BATCH_PLAN_ID.into(), "");
        completed.tool = plan::NAME.into();
        completed.is_error = false;
        completed.output = ToolOutput::Markdown(TextOutput {
            state: Some(written.annotation().unwrap().into()),
            ..REWRITTEN_PLAN.into()
        });
        app.update(agent_msg(AgentEvent::ToolDone(Box::new(completed))));
        assert_eq!(rendered(&mut app).contains(REWRITTEN_PLAN), !unsaved);
        assert_eq!(app.workbench.has_unsaved(&path), unsaved);
        assert!(!path.exists());
    }

    /// Implements the open plan in place, then delivers the Build run's write
    /// of it. The tab takes the write, while the plan stays in drafting, no
    /// form opens, and no plan card takes the place of the call's own card.
    fn assert_a_build_write_only_refreshes(app: &mut App, target: PlanTarget) {
        assert!(!app.implement_plan(false).is_empty());
        app.state.applied_mode = Mode::Build;
        let plan = app.state.plan.clone();
        let written = PlanWriteResult::new(target, REWRITTEN_PLAN.into());

        app.update(done(
            plan::NAME,
            Some(written.annotation().unwrap()),
            Vec::new(),
        ));

        assert!(rendered(app).contains(REWRITTEN_PLAN), "{STALE_PLAN}");
        assert_eq!(app.state.plan, plan);
        assert!(!app.state.plan.is_ready());
        assert!(!app.plan_form.is_visible());
        assert!(!app.main_chat().last_message_is_plan());
    }

    #[test]
    fn a_build_write_only_refreshes_the_open_local_plan() {
        let Planned {
            plan,
            mut app,
            _dirs,
        } = planned(Draft::Written);
        open_plan(&mut app);
        assert_a_build_write_only_refreshes(&mut app, PlanTarget::Local(plan));
    }

    #[test_case(false; "clean")]
    #[test_case(true; "unsaved")]
    fn batch_plan_refresh_follows_completion_order_not_roster_order(unsaved: bool) {
        let Planned {
            plan: path,
            mut app,
            _dirs,
        } = planned(Draft::Written);
        open_plan(&mut app);
        if unsaved {
            type_edit(&mut app);
        }
        let entry = |content: &str| BatchToolEntry {
            tool: plan::NAME.into(),
            effect: ToolEffect::Mutating,
            summary: String::new(),
            status: BatchToolStatus::Success,
            input: None,
            raw_input: None,
            output: Some(ToolOutput::Markdown(TextOutput {
                state: Some(
                    PlanWriteResult::new(PlanTarget::Local(path.clone()), content.into())
                        .annotation()
                        .unwrap()
                        .into(),
                ),
                ..content.into()
            })),
            annotation: None,
            model_suffix: None,
            refused: false,
            accounting: Default::default(),
            provenance: None,
            revised: false,
        };
        let earlier = entry(EARLIER_PLAN);
        let later = entry(REWRITTEN_PLAN);
        let output = ToolOutput::Batch {
            entries: vec![later.clone(), earlier.clone()],
            text: String::new(),
        };
        let mut roster = output.clone();
        if let ToolOutput::Batch { entries, .. } = &mut roster {
            for child in entries {
                child.status = BatchToolStatus::Running;
                child.output = None;
            }
        }
        fs::remove_file(&path).unwrap();
        app.status = Status::Streaming;
        app.run_id = 1;
        app.update(agent_msg(AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: BATCH_PLAN_ID.into(),
            tool: BATCH_TOOL_NAME.into(),
            effect: ToolEffect::Orchestrator,
            summary: String::new(),
            annotation: None,
            input: None,
            raw_input: None,
            output: Some(roster),
            render_header: None,
            early: false,
        }))));
        for (index, entry) in [(1, earlier.clone()), (0, later.clone()), (1, earlier)] {
            app.update(agent_msg(AgentEvent::BatchProgress(Box::new(
                BatchProgressEvent {
                    id: BATCH_PLAN_ID.into(),
                    index,
                    entry,
                },
            ))));
        }
        let mut completed = ToolDoneEvent::error(BATCH_PLAN_ID.into(), "");
        completed.tool = BATCH_TOOL_NAME.into();
        completed.is_error = false;
        completed.output = output;
        app.update(agent_msg(AgentEvent::ToolDone(Box::new(completed))));
        assert_eq!(rendered(&mut app).contains(REWRITTEN_PLAN), !unsaved);
        assert_eq!(app.workbench.has_unsaved(&path), unsaved);
        assert!(!path.exists());
        let saved = &app.state.session.tool_outputs()[BATCH_PLAN_ID];
        let restored: ToolOutput =
            serde_json::from_str(&serde_json::to_string(saved).unwrap()).unwrap();
        let ToolOutput::Batch { entries, .. } = restored else {
            unreachable!()
        };
        assert_eq!(entries[0].plan_write_result(), later.plan_write_result());
    }

    #[test]
    fn the_plan_from_the_caudra_section_opens_under_its_label() {
        let Planned {
            plan,
            mut app,
            _dirs,
        } = planned(Draft::Written);

        app.open_caudra_path(&plan, false);

        assert_eq!(app.workbench.layout().tabs, [plan], "{PLAN_NOT_OPENED}");
        assert!(rendered(&mut app).contains(PLAN_STATUS), "{NOT_LABELLED}");
    }

    #[test]
    fn a_note_from_the_caudra_section_opens_under_its_name() {
        let project = private_tempdir();
        let mut app = test_app();
        app.state.session_mut().cwd = project.path().to_string_lossy().into_owned();
        let [_, notes] = project_document_dirs(&app.storage, project.path());
        fs::create_dir_all(&notes).expect(WRITTEN);
        let note = notes.join(NOTE_FILE);
        fs::write(&note, PLAN_TEXT).expect(WRITTEN);

        app.open_caudra_path(&note, false);

        assert_eq!(app.workbench.layout().tabs, [note], "{NOTE_NOT_OPENED}");
        assert!(rendered(&mut app).contains(NOTE_STATUS), "{NOT_LABELLED}");
    }

    #[test]
    fn any_other_caudra_file_opens_as_itself() {
        let config = private_tempdir();
        let file = config.path().join(CONFIG_FILE);
        fs::write(&file, PLAN_TEXT).expect(WRITTEN);
        let mut app = test_app();

        app.open_caudra_path(&file, false);

        assert_eq!(
            app.workbench.layout().tabs,
            [file],
            "{OPENED_AS_SOMETHING_ELSE}"
        );
        let frame = rendered(&mut app);
        assert!(
            !frame.contains(PLAN_STATUS_PREFIX) && !frame.contains(NOTE_STATUS),
            "{OPENED_AS_SOMETHING_ELSE}"
        );
    }

    #[test]
    fn a_verified_policy_file_opens_in_the_editor_that_checks_it() {
        let directory = private_tempdir();
        let path = directory.path().join(POLICY_SOURCE);
        fs::write(&path, PLAN_TEXT).expect(WRITTEN);
        let locator =
            VerifiedLocalSourceLocator::from_loaded_entrypoint(&path, PLAN_TEXT.as_bytes())
                .expect(WRITTEN);
        let plugins = Arc::new(PluginRuleStore::default());
        let rule = PermissionRule {
            tool: ToolKey::native(POLICY_TOOL),
            scope: None,
            effect: Effect::Deny,
        };
        plugins.replace_with_source(POLICY_PLUGIN, vec![rule], Some(locator));
        let mut app = test_app();
        app.permissions = Arc::new(PermissionManager::new_persistent_in(
            PermissionsConfig::default(),
            directory.path().to_path_buf(),
            plugins,
            app.storage.clone(),
        ));
        app.toggle_workbench();

        app.open_caudra_path(&path, false);
        app.finish_permission_jobs();

        assert!(app.parked_workbench.is_some(), "{POLICY_UNCHECKED}");
    }

    /// Scratch is the temp directory the agent was told about, which stays
    /// where startup put it when the session moves to another directory.
    #[test_case(false ; "where_it_started")]
    #[test_case(true ; "after_moving")]
    fn the_caudra_section_names_this_sessions_own_directories(moved: bool) {
        let mut app = test_app();
        let elsewhere = private_tempdir();
        if moved {
            app.state.session_mut().cwd = elsewhere.path().to_string_lossy().into_owned();
        }

        let mounts = app.caudra_mounts(GENERAL);

        let cwd = Path::new(&app.state.session.cwd);
        let [plans, notes] = project_document_dirs(&app.storage, cwd);
        let expected = vec![
            (PLANS_MOUNT, plans, false),
            (MEMORIES_MOUNT, notes, false),
            (SCRATCH_MOUNT, std::env::temp_dir(), false),
        ];
        let config = caudra_storage::paths::config_dir_path().expect(WRONG_MOUNTS);
        let listed: Vec<_> = mounts
            .into_iter()
            .map(|mount| (mount.label, mount.root, mount.managed))
            .collect();
        let expected: Vec<_> = [(CONFIG_MOUNT, config, false)]
            .into_iter()
            .chain(expected)
            .map(|(label, root, managed)| (label.to_owned(), root, managed))
            .collect();
        assert_eq!(listed, expected, "{WRONG_MOUNTS}");
    }

    #[test]
    fn the_mounts_are_worked_out_again_only_once_the_session_moves() {
        let mut app = test_app();
        let elsewhere = private_tempdir();

        assert!(app.sync_workbench_mounts(), "{WRONG_MOUNTS}");
        assert!(!app.sync_workbench_mounts(), "{MOUNTS_REREAD}");
        app.state.session_mut().cwd = elsewhere.path().to_string_lossy().into_owned();
        assert!(app.sync_workbench_mounts(), "{WRONG_MOUNTS}");
        let space = SpaceId::generate();
        app.state.session_mut().set_space(Some(space));
        assert!(app.sync_workbench_mounts(), "{WRONG_MOUNTS}");
        let mounted = app.workbench_mounts.as_ref().map(|scope| scope.space);
        assert_eq!(mounted, Some(space));
    }
}
