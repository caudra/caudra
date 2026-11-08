//! The TUI and a controller reverting one session's files through the same
//! engine and the same preview.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::PromptAdmission;
use caudra_agent::agent::change_recording::{ChangeRecorder, ChangeSource, RecordClient};
use caudra_agent::headless::Duty;
use caudra_agent::session::changes::{
    ChangeStores, NO_RECORDED_CHANGES, PREVIEW_OUTRUN, holder_of,
};
use caudra_agent::session::control::{
    ControlReply, QueueControl, QueueItem, QueuedMessage, RestoreMode, RestoreOutcome,
    RestoreRefusal, SessionCommand, Transition,
};
use caudra_providers::{HistoryItem, Message};
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::projects::workspace_key;
use caudra_storage::sessions::RecordCoverage;
use caudra_workcell::WorkcellHost;
use caudra_workspace::{
    RecordLimits, RecordRequest, RecordScope, WorkspaceChangeService, WorkspacePath,
};
use tempfile::TempDir;
use test_case::test_case;

use super::SessionControls;
use crate::app::step::{Finish, Step};
use crate::event_loop::tests::stored_runtime_prepared;
use crate::event_loop::{SessionRuntime, SpawnCtx};

const PROMPT: &str = "change the file";
const CHANGED: &str = "changed.txt";
const BEFORE: &str = "before";
const AFTER: &str = "after";
const CALL_ID: &str = "call-1";
const WORKSPACE: &str = "workspace";
const STATE: &str = "state";
const QUEUED: &str = "and then the next thing";
const RUN_DEADLINE: Duration = Duration::from_secs(30);
const RUN_NOT_FINISHED: &str = "the queued run never finished";
const NO_RUNTIME_RESTORE: &str = "the tab started no restore its runtime runs";
const LIMITS: RecordLimits = RecordLimits {
    max_files: 1_000,
    max_file_bytes: 1024 * 1024,
    max_total_bytes: 16 * 1024 * 1024,
};

/// A session whose one call changed `CHANGED` after its prompt, recorded in
/// a real store.
struct Recorded {
    sessions: Vec<SessionRuntime>,
    ctx: SpawnCtx,
    items: Vec<HistoryItem>,
    service: Arc<dyn WorkspaceChangeService>,
    file: PathBuf,
    _dir: TempDir,
}

impl Recorded {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let [workspace, state] = [WORKSPACE, STATE].map(|name| dir.path().join(name));
        for path in [&workspace, &state] {
            fs::create_dir(path).unwrap();
        }
        let file = workspace.join(CHANGED);
        fs::write(&file, BEFORE).unwrap();
        let service = WorkcellHost::new(&workspace)
            .unwrap()
            .change_service(&workspace, &StateDir::from_path(state));
        let items = crate::history_items(&[Message::user(PROMPT.into())]);
        let (runtime, ctx) = stored_runtime_prepared(|app, ctx| {
            ctx.persistence = Duty::Runtime;
            let request = RecordRequest {
                scope: RecordScope::Paths([WorkspacePath::new(CHANGED).unwrap()].into()),
                holder: holder_of(app.state.session.id).unwrap(),
                client: serde_json::to_value(RecordClient {
                    call_id: CALL_ID.into(),
                    root_call_id: CALL_ID.into(),
                    at: CaudraId::generate(),
                })
                .unwrap(),
                limits: LIMITS,
            };
            let ticket = smol::block_on(service.begin(&request)).unwrap();
            fs::write(&file, AFTER).unwrap();
            smol::block_on(service.finish(&ticket)).unwrap();
            let session = app.state.session_mut();
            session.cwd = workspace.to_string_lossy().into_owned();
            session.replace_messages(items.clone());
            session.meta.record_coverage = Some(RecordCoverage {
                store: workspace_key(&workspace).unwrap(),
                since: None,
            });
            let service = Arc::clone(&service);
            ctx.change_stores =
                ChangeStores::new(Some(Arc::new(move |_: &Path| Some(Arc::clone(&service)))));
        });
        Self {
            sessions: vec![runtime],
            ctx,
            items,
            service,
            file,
            _dir: dir,
        }
    }

    fn controls(&mut self) -> SessionControls<'_> {
        SessionControls {
            sessions: &mut self.sessions,
            ctx: &self.ctx,
        }
    }

    fn prompt(&self) -> CaudraId {
        self.items[0].id
    }

    /// A controller asks for the file revert at the prompt.
    fn controller_reverts(&mut self) -> RestoreOutcome {
        let item_id = self.prompt();
        self.controls()
            .control(0, |reply| SessionCommand::Revert {
                item_id,
                mode: RestoreMode::Files,
                reply,
            })
            .unwrap()
    }

    /// The TUI asks the session's runtime for the file revert at the prompt, and hears how
    /// it ended as a controller would.
    fn tui_reverts(&mut self) -> RestoreOutcome {
        let item_id = self.prompt();
        let app = &mut self.sessions[0].app;
        app.revert_to(item_id, RestoreMode::Files);
        let Some(Step::RuntimeRestore { finish, .. }) = &mut app.step else {
            panic!("{NO_RUNTIME_RESTORE}");
        };
        let (reply, answer) = ControlReply::channel();
        *finish = Finish::Controller(reply);
        self.controls().finish_step(0).unwrap();
        answer.try_recv().unwrap().unwrap()
    }

    fn file(&self) -> String {
        fs::read_to_string(&self.file).unwrap()
    }

    /// Gives the session the recorder its runs read, as binding a recording
    /// session does.
    fn record_runs(&mut self) {
        let app = &mut self.sessions[0].app;
        let recorder = ChangeRecorder::new(
            ChangeSource::Bound(Arc::clone(&self.service)),
            holder_of(app.state.session.id).unwrap(),
            self.file.parent().unwrap().to_path_buf(),
            &app.snapshots_config,
        )
        .unwrap();
        app.change_recorder.store(Some(Arc::new(recorder.clone())));
        app.changes.recorder = Some(recorder);
    }

    /// The agent loop takes a queued prompt on its own and runs it to the end.
    fn run_queued_prompt(&self) {
        let runtime = &self.sessions[0];
        let message = QueuedMessage {
            text: QUEUED.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        runtime.handles.queue.sender().push(QueueItem::Message {
            text: QUEUED.into(),
            prepared: false,
            image_count: 0,
            paste_ranges: Vec::new(),
            input: Box::new(runtime.app.build_agent_input(&message)),
            run_id: runtime.app.run_id,
            admission: PromptAdmission::Queue,
            displayed: false,
            controller: None,
        });
        runtime.handles.allow_next_turn(true);
        runtime
            .handles
            .queue
            .sender()
            .run_finished()
            .recv_timeout(RUN_DEADLINE)
            .expect(RUN_NOT_FINISHED);
    }

    fn pending_reverts(&self) -> usize {
        let holder = holder_of(self.sessions[0].app.state.session.id).unwrap();
        smol::block_on(self.service.status(&holder))
            .unwrap()
            .pending
            .len()
    }
}

impl Drop for Recorded {
    fn drop(&mut self) {
        for runtime in self.sessions.drain(..) {
            runtime.handles.cancel();
        }
    }
}

#[test_case(true; "the_tui_confirms_first")]
#[test_case(false; "the_controller_confirms_first")]
fn the_tui_and_the_ade_confirm_one_preview_at_once_and_exactly_one_applies(tui_first: bool) {
    let mut recorded = Recorded::new();
    let previewed = recorded.controller_reverts();

    let confirmations = if tui_first {
        [recorded.tui_reverts(), recorded.controller_reverts()]
    } else {
        [recorded.controller_reverts(), recorded.tui_reverts()]
    };

    assert_eq!(previewed, RestoreOutcome::Preview);
    assert_eq!(
        confirmations,
        [
            RestoreOutcome::Applied,
            RestoreOutcome::Refused(RestoreRefusal::Files(NO_RECORDED_CHANGES.into()))
        ]
    );
    assert_eq!(recorded.file(), BEFORE);
    assert_eq!(recorded.pending_reverts(), 1);
}

#[test]
fn a_restore_releases_the_file_revert_previewed_before_it() {
    let mut recorded = Recorded::new();
    let previewed = recorded.tui_reverts();
    let history = recorded.items.clone();
    let rewrite_generation = recorded.sessions[0]
        .app
        .state
        .session
        .meta
        .rewrite_generation;

    recorded
        .controls()
        .control(0, |reply| SessionCommand::Transition {
            transition: Transition::Restore {
                history,
                rewrite_generation,
                model: None,
            },
            reply,
        })
        .unwrap();
    let asked_again = recorded.controller_reverts();

    assert_eq!(
        [previewed, asked_again],
        [RestoreOutcome::Preview, RestoreOutcome::Preview]
    );
    assert_eq!(recorded.file(), AFTER);
    assert_eq!(recorded.pending_reverts(), 0);
}

#[test]
fn a_queued_run_the_agent_starts_on_its_own_refuses_the_revert_previewed_before_it() {
    let mut recorded = Recorded::new();
    recorded.record_runs();
    let previewed = recorded.tui_reverts();

    recorded.run_queued_prompt();
    let confirmed = recorded.tui_reverts();

    assert_eq!(
        [previewed, confirmed],
        [
            RestoreOutcome::Preview,
            RestoreOutcome::Refused(RestoreRefusal::Files(PREVIEW_OUTRUN.into()))
        ]
    );
    assert_eq!(recorded.file(), AFTER);
    assert_eq!(recorded.pending_reverts(), 0);
}
